use super::{
    SID_RAW_MEDIA,
    inspect::PdfMetadata,
    print_replica_thumbs::{jpeg_has_rst_marker, make_pdf_cover_jpeg, pdf_resource_dim_ion},
};
use anyhow::Result;
use kt_core::progress::ProgressThrottler;
use kt_epub::epub_kfx::EpubCompileOverrides;
use kt_ion::{IonValue, SymbolTable};
use kt_kfx::kfx::{EntityPayload, KfxEntity};
use kt_media::covers::generate_typographic_cover_jpeg;
use rustc_hash::FxHashMap;
use std::io::Cursor;

pub(super) struct PrintReplicaPageOutput {
    pub(super) section_sids: Vec<u32>,
    pub(super) page_eids: Vec<i64>,
    pub(super) thumb_res_sids: Vec<Option<u32>>,
    pub(super) positions: Vec<IonValue>,
    pub(super) offsets: Vec<IonValue>,
    pub(super) has_jpg_rst_marker: bool,
}

pub(super) fn resolve_print_replica_cover(
    meta: &PdfMetadata,
    title: &str,
    author: &str,
    overrides: &EpubCompileOverrides<'_>,
    extracted_pdf_cov: Option<&[u8]>,
) -> Result<(Vec<u8>, i128, i128)> {
    let effective_custom_cover: Option<&[u8]> = overrides
        .custom_cover_jpeg
        .filter(|b| !b.is_empty())
        .or_else(|| extracted_pdf_cov.filter(|b| !b.is_empty()));
    if let Some(custom) = effective_custom_cover
        && let Some((w, h)) = image::ImageReader::new(Cursor::new(custom))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
        && w > 0
        && h > 0
    {
        return Ok((custom.to_vec(), w as i128, h as i128));
    }
    if overrides.auto_generate_cover {
        let gen_title = if title.trim().is_empty() {
            &meta.title
        } else {
            title
        };
        let gen_author = if author.trim().is_empty() {
            &meta.author
        } else {
            author
        };
        let badge = overrides.series.map(|s| {
            if let Some(pos) = overrides.series_index.filter(|p| !p.trim().is_empty()) {
                format!("{s} · #{pos}")
            } else {
                s.to_owned()
            }
        });
        if let Ok(generated) =
            generate_typographic_cover_jpeg(gen_title, gen_author, badge.as_deref())
            && let Some((w, h)) = image::ImageReader::new(Cursor::new(&generated))
                .with_guessed_format()
                .ok()
                .and_then(|r| r.into_dimensions().ok())
            && w > 0
            && h > 0
        {
            return Ok((generated, w as i128, h as i128));
        }
    }
    Ok((make_pdf_cover_jpeg()?, 300, 420))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_print_replica_page_entities<F>(
    meta: &PdfMetadata,
    page_thumbs: &mut [Option<(Vec<u8>, u32, u32)>],
    pdf_raw_sid: u32,
    mut has_jpg_rst_marker: bool,
    symtab: &mut SymbolTable,
    entities: &mut Vec<KfxEntity>,
    contains: &mut Vec<IonValue>,
    dependencies: &mut Vec<IonValue>,
    progress: &mut F,
) -> PrintReplicaPageOutput
where
    F: FnMut(&str, f32),
{
    let total_pages = meta.page_count;
    let mut section_sids: Vec<u32> = Vec::with_capacity(total_pages);
    let mut positions: Vec<IonValue> = Vec::with_capacity(total_pages);
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 1);
    let mut page_eids: Vec<i64> = Vec::with_capacity(total_pages);
    let mut thumb_res_sids: Vec<Option<u32>> = Vec::with_capacity(total_pages);

    let mut white_bg_style_sid: Option<u32> = None;
    let mut pdf_pos_styles: FxHashMap<(i128, i128, i128), u32> = FxHashMap::default();
    let px_dim = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(319)),
        ])
    };

    let mut cur_pid = 0i64;
    let mut page_throttler = ProgressThrottler::default_cadence();
    for (i, page_box) in meta.pages.iter().enumerate() {
        let sec_sid = symtab.intern(&format!("c{i}"));
        let story_sid = symtab.intern(&format!("l{i}"));
        let res_sid = symtab.intern(&format!("e{i}"));
        section_sids.push(sec_sid);

        let w_pt = page_box.width_pt.max(100.0);
        let h_pt = page_box.height_pt.max(100.0);
        let int_scale = (2400.0 / w_pt.max(h_pt)).ceil().clamp(3.0, 5.0);
        let canvas_w = (w_pt * int_scale).round().max(100.0) as i128;
        let canvas_h = (h_pt * int_scale).round().max(100.0) as i128;
        let aspect = w_pt / h_pt;
        let (frame_w, left_pad) = if (0.55..0.748).contains(&aspect) {
            let target_w = ((canvas_h as f64) * 0.75).round() as i128;
            if target_w > canvas_w + 1 {
                let pad = (target_w - canvas_w) / 2;
                (canvas_w + pad * 2, pad)
            } else {
                (canvas_w, 0)
            }
        } else {
            (canvas_w, 0)
        };
        let white_sid = if left_pad > 0 {
            Some(*white_bg_style_sid.get_or_insert_with(|| {
                let sid = symtab.intern("s_page_white");
                entities.push(KfxEntity {
                    ftype: 157,
                    fid: Some(sid),
                    payload: EntityPayload::Ion(IonValue::Struct(vec![
                        (173, IonValue::Symbol(sid)),
                        (70, IonValue::Int(0xFFFF_FFFFi128)),
                    ])),
                });
                contains.push(IonValue::Symbol(sid));
                sid
            }))
        } else {
            None
        };
        let pdf_pos_sid = if left_pad > 0 {
            let key = (left_pad, canvas_w, canvas_h);
            let idx = pdf_pos_styles.len();
            Some(*pdf_pos_styles.entry(key).or_insert_with(|| {
                let sid = symtab.intern(&format!("s_pdf_pos_{idx}"));
                entities.push(KfxEntity {
                    ftype: 157,
                    fid: Some(sid),
                    payload: EntityPayload::Ion(IonValue::Struct(vec![
                        (173, IonValue::Symbol(sid)),
                        (183, IonValue::Symbol(324)),
                        (58, px_dim(0)),
                        (59, px_dim(left_pad)),
                        (56, px_dim(canvas_w)),
                        (57, px_dim(canvas_h)),
                    ])),
                });
                contains.push(IonValue::Symbol(sid));
                sid
            }))
        } else {
            None
        };
        let eid = 1000 + (i as i64) * 3;
        page_eids.push(eid);

        // Optional rendered JPEG page thumbnail (`$164 e{i}_thumb` + `$417 resource/rsrc{i}_thumb.jpg`)
        let mut thumb_res_sid: Option<u32> = None;
        if let Some((thumb_jpg, tw, th)) = page_thumbs.get_mut(i).and_then(Option::take) {
            if !has_jpg_rst_marker && jpeg_has_rst_marker(&thumb_jpg) {
                has_jpg_rst_marker = true;
            }
            let t_res = symtab.intern(&format!("e{i}_thumb"));
            let t_loc = format!("resource/rsrc{i}_thumb.jpg");
            let t_raw = symtab.intern(&t_loc);
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(t_res),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(t_loc)),
                    (422, IonValue::dec_int(tw as i128)),
                    (423, IonValue::dec_int(th as i128)),
                    (175, IonValue::Symbol(t_res)),
                ])),
            });
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(t_raw),
                payload: EntityPayload::Raw(thumb_jpg),
            });
            contains.push(IonValue::Symbol(t_res));
            contains.push(IonValue::Symbol(t_raw));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(t_res)),
                (254, IonValue::List(vec![IonValue::Symbol(t_raw)])),
            ]));
            thumb_res_sid = Some(t_res);
        }
        thumb_res_sids.push(thumb_res_sid);

        // $164 PDF page resource ($161: $565 pdf, $564 page_index: i, optional $214 thumbnail)
        let mut res_fields = vec![
            (161, IonValue::Symbol(565)), // pdf
            (162, IonValue::String("application/pdf".into())),
            (165, IonValue::String("resource/book.pdf".into())),
            (564, IonValue::Int(i as i128)), // 0-based PDF page_index
            (422, pdf_resource_dim_ion(w_pt)),
            (423, pdf_resource_dim_ion(h_pt)),
            (175, IonValue::Symbol(res_sid)),
        ];
        if let Some(t_res) = thumb_res_sid {
            res_fields.push((
                214,
                IonValue::Annotated(vec![164], Box::new(IonValue::Symbol(t_res))),
            ));
        }
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(res_fields)),
        });

        // $260 section
        let mut tpl_fields = vec![
            (155, IonValue::Int(eid as i128)),
            (176, IonValue::Symbol(story_sid)),
            (66, IonValue::Int(frame_w)),
            (67, IonValue::Int(canvas_h)),
            (156, IonValue::Symbol(326)), // scale_fit
            (140, IonValue::Symbol(320)), // center
            (159, IonValue::Symbol(270)), // container
        ];
        if let Some(wsid) = white_sid {
            tpl_fields.push((157, IonValue::Symbol(wsid)));
        }
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(vec![IonValue::Struct(tpl_fields)])),
            ])),
        });

        // $259 storyline
        let pdf_node = if let Some(psid) = pdf_pos_sid {
            IonValue::Struct(vec![
                (155, IonValue::Int((eid + 2) as i128)),
                (175, IonValue::Symbol(res_sid)),
                (546, IonValue::Symbol(377)),
                (159, IonValue::Symbol(271)),
                (157, IonValue::Symbol(psid)),
            ])
        } else {
            IonValue::Struct(vec![
                (155, IonValue::Int((eid + 2) as i128)),
                (56, IonValue::Int(canvas_w)),
                (57, IonValue::Int(canvas_h)),
                (175, IonValue::Symbol(res_sid)),
                (546, IonValue::Symbol(377)),
                (159, IonValue::Symbol(271)),
                (183, IonValue::Symbol(324)),
            ])
        };
        let mut outer_box_fields = vec![
            (155, IonValue::Int((eid + 1) as i128)),
            (56, IonValue::Int(frame_w)),
            (57, IonValue::Int(canvas_h)),
            (546, IonValue::Symbol(377)),
            (156, IonValue::Symbol(323)),
            (159, IonValue::Symbol(270)),
        ];
        if let Some(wsid) = white_sid {
            outer_box_fields.push((157, IonValue::Symbol(wsid)));
        }
        outer_box_fields.push((146, IonValue::List(vec![pdf_node])));
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(outer_box_fields)]),
                ),
            ])),
        });

        contains.extend([
            IonValue::Symbol(sec_sid),
            IonValue::Symbol(story_sid),
            IonValue::Symbol(res_sid),
        ]);
        let mut sec_deps = vec![IonValue::Symbol(res_sid)];
        if let Some(t_res) = thumb_res_sid {
            sec_deps.push(IonValue::Symbol(t_res));
        }
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(sec_sid)),
            (254, IonValue::List(sec_deps)),
        ]));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(pdf_raw_sid)])),
        ]));

        positions.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(vec![
                    IonValue::Int(eid as i128),
                    IonValue::Int((eid + 1) as i128),
                    IonValue::Int((eid + 2) as i128),
                ]),
            ),
            (174, IonValue::Symbol(sec_sid)),
        ]));
        for off in 0..3i64 {
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int((eid + off) as i128)),
            ]));
            cur_pid += 1;
        }

        let done_pages = i + 1;
        if page_throttler.should_emit_strided(done_pages, total_pages, 4) {
            progress(
                &format!("Building Print Replica PDF · page {done_pages} of {total_pages}"),
                0.56 + 0.22 * (done_pages as f32 / total_pages.max(1) as f32),
            );
        }
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    PrintReplicaPageOutput {
        section_sids,
        page_eids,
        thumb_res_sids,
        positions,
        offsets,
        has_jpg_rst_marker,
    }
}
