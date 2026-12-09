use super::{
    ComicBuildCtx, ComicKfxOptions, ComicTextPopup, PageDerivedAssets, ResourceIds, SID_RAW_MEDIA,
    popup_cards::{crop_panel_popup_jpeg, render_popup_card_jpeg},
};
use crate::kfx::{EntityPayload, KfxEntity};
use anyhow::{Result, bail};
use kt_core::progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress, ProgressThrottler};
use kt_ion::IonValue;
use kt_media::images::{MediaBlob, PreparedPage, check_cancelled, jpeg_scan_has_restart_marker};
use rustc_hash::FxHashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
};

/// When `has_text_popups` is active (`PopupPanelReadingViewController`), pre-crop each image
/// panel (`e_panel_{n}`) BEFORE `pages[index].blob` is moved into `$417` raw media so every
/// `$439` image panel target renders with `(0, 0)` inner offsets (dead-centered & unclipped).
pub(super) fn pack_panel_crop_cards(
    ctx: &mut ComicBuildCtx,
    pages: &[PreparedPage],
    derived: &[PageDerivedAssets],
) -> FxHashMap<(usize, usize), (u32, u32, u32)> {
    let mut panel_card_resources: FxHashMap<(usize, usize), (u32, u32, u32)> = FxHashMap::default();
    let mut panel_res_counter: usize = 0;
    let mut cached_spool_file: Option<(std::path::PathBuf, std::fs::File)> = None;
    for (page_idx, d) in derived.iter().enumerate() {
        if d.panels.is_empty() {
            continue;
        }
        let Ok(raw_bytes) = pages[page_idx]
            .blob
            .read_cow_with_cache(&mut cached_spool_file)
        else {
            continue;
        };
        let Ok(decoded) = image::load_from_memory(&raw_bytes) else {
            continue;
        };
        let rgb = decoded.into_rgb8();
        for (panel_idx, panel) in d.panels.iter().enumerate() {
            if let Some((card_jpg, card_w, card_h)) = crop_panel_popup_jpeg(&rgb, panel.rect) {
                let p_res_sid = ctx.symtab.intern(&format!("e_panel_{panel_res_counter}"));
                let p_loc = format!("resource/rsrc_panel_{panel_res_counter}.jpg");
                let p_raw_sid = ctx.symtab.intern(&p_loc);
                panel_res_counter += 1;
                ctx.entities.push(KfxEntity {
                    ftype: 164,
                    fid: Some(p_res_sid),
                    payload: EntityPayload::Ion(IonValue::Struct(vec![
                        (161, IonValue::Symbol(285)),
                        (162, IonValue::String("image/jpg".into())),
                        (165, IonValue::String(p_loc)),
                        (422, IonValue::dec_int(card_w as i128)),
                        (423, IonValue::dec_int(card_h as i128)),
                        (175, IonValue::Symbol(p_res_sid)),
                    ])),
                });
                ctx.entities.push(KfxEntity {
                    ftype: SID_RAW_MEDIA,
                    fid: Some(p_raw_sid),
                    payload: EntityPayload::RawBlob(MediaBlob::Memory(card_jpg)),
                });
                ctx.contains.push(IonValue::Symbol(p_res_sid));
                ctx.contains.push(IonValue::Symbol(p_raw_sid));
                ctx.dependencies.push(IonValue::Struct(vec![
                    (155, IonValue::Symbol(p_res_sid)),
                    (254, IonValue::List(vec![IonValue::Symbol(p_raw_sid)])),
                ]));
                panel_card_resources.insert((page_idx, panel_idx), (p_res_sid, card_w, card_h));
            }
        }
    }
    panel_card_resources
}

/// Emit each page's `$164` external_resource (+ optional HDV `$635` variant w/ 512x512 tiles
/// + optional `$214` thumbnail).
#[allow(clippy::too_many_arguments)]
pub(super) fn pack_page_resources<F>(
    ctx: &mut ComicBuildCtx,
    pages: &mut [PreparedPage],
    derived: &mut [PageDerivedAssets],
    res_ids: &ResourceIds,
    cancel: Option<&AtomicBool>,
    pack_start: f32,
    pack_span: f32,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(&str, f32),
{
    let total_pages = pages.len();
    let mut pack_throttler = ProgressThrottler::default_cadence();
    for (index, page) in pages.iter_mut().enumerate() {
        check_cancelled(cancel)?;
        let w = page.width as i128;
        let h = page.height as i128;
        let resource = res_ids.resource_ids[index];
        let raw_id = res_ids.raw_ids[index];
        let format_sid = if page.format == "png" { 284 } else { 285 };
        let mime_str = if page.format == "png" {
            "image/png"
        } else {
            "image/jpg"
        };

        // Optional thumbnail resource ($214: $164:: thumb_res_sid).
        // Per Amazon's KFX entity_dependencies ($419) spec, a $164 resource ONLY lists
        // $417 raw_media in its own $254 dependencies; the parent $260 section lists both
        // the primary $164 resource and its $214 thumbnail $164 resource.
        let mut thumb_res_ref: Option<IonValue> = None;
        if let (Some((thumb_blob, tw, th)), Some(t_res), Some(t_raw)) = (
            derived[index].thumbnail_jpeg.take(),
            res_ids.thumb_res_ids[index],
            res_ids.thumb_raw_ids[index],
        ) {
            let t_loc = format!("resource/rsrc{index}_thumb.jpg");
            ctx.entities.push(KfxEntity {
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
            ctx.entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(t_raw),
                payload: EntityPayload::RawBlob(thumb_blob),
            });
            ctx.contains.push(IonValue::Symbol(t_res));
            ctx.contains.push(IonValue::Symbol(t_raw));
            ctx.dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(t_res)),
                (254, IonValue::List(vec![IonValue::Symbol(t_raw)])),
            ]));
            thumb_res_ref = Some(IonValue::Annotated(
                vec![164],
                Box::new(IonValue::Symbol(t_res)),
            ));
        }

        let mut res_fields: Vec<(u32, IonValue)>;
        let mut res_deps = Vec::new();

        // HDV Tiled Image: Amazon `KindleImageProcessor` schema keeps a mandatory SD fallback
        // (`<= 1920px` JPEG) on the primary `$164` (`eN` -> `$165: "resource/rsrcN"`), and attaches
        // the full-resolution 512x512 tiled grid as a separate `$164` (`eN-hd`) via `$635 yj.variants`.
        if let Some(tiled) = derived[index].hdv_tiles.take() {
            let (sd_blob, sd_w, sd_h) = tiled.sd_fallback;
            let hd_res = res_ids.hdv_res_ids[index]
                .expect("HDV tiled page must have interned variant $164 symbol");
            let sd_loc = format!("resource/rsrc{index}");

            if !ctx.has_jpeg_rst_marker
                && matches!(
                    sd_blob,
                    MediaBlob::Memory(ref bytes) if jpeg_scan_has_restart_marker(bytes)
                )
            {
                ctx.has_jpeg_rst_marker = true;
            }
            ctx.entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_id),
                payload: EntityPayload::RawBlob(sd_blob),
            });
            ctx.contains.push(IonValue::Symbol(raw_id));
            res_deps.push(IonValue::Symbol(raw_id));

            res_fields = vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (165, IonValue::String(sd_loc)),
                (422, IonValue::dec_int(sd_w as i128)),
                (423, IonValue::dec_int(sd_h as i128)),
                (175, IonValue::Symbol(resource)),
            ];
            if let Some(t_ref) = thumb_res_ref {
                res_fields.push((214, t_ref));
            }
            res_fields.push((635, IonValue::List(vec![IonValue::Symbol(hd_res)])));

            let mut tile_rows_ion = Vec::with_capacity(tiled.rows.len());
            let mut hd_tile_deps = Vec::new();
            for (ty, row) in tiled.rows.into_iter().enumerate() {
                let mut row_ion = Vec::with_capacity(row.len());
                for (tx, tile_blob) in row.into_iter().enumerate() {
                    let loc = format!("resource/rsrc{index}-hd-tile-{tx}-{ty}");
                    let tile_sid = ctx.symtab.intern(&loc);
                    ctx.entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(tile_sid),
                        payload: EntityPayload::RawBlob(tile_blob),
                    });
                    ctx.contains.push(IonValue::Symbol(tile_sid));
                    hd_tile_deps.push(IonValue::Symbol(tile_sid));
                    row_ion.push(IonValue::String(loc));
                }
                tile_rows_ion.push(IonValue::List(row_ion));
            }
            let mut hd_fields = vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(hd_res)),
                (637, IonValue::Int(tiled.tile_w as i128)),
                (638, IonValue::Int(tiled.tile_h as i128)),
            ];
            if tiled.padding > 0 {
                hd_fields.push((797, IonValue::Int(tiled.padding as i128)));
            }
            hd_fields.push((636, IonValue::List(tile_rows_ion)));
            ctx.entities.push(KfxEntity {
                ftype: 164,
                fid: Some(hd_res),
                payload: EntityPayload::Ion(IonValue::Struct(hd_fields)),
            });
            ctx.contains.push(IonValue::Symbol(hd_res));
            ctx.dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(hd_res)),
                (254, IonValue::List(hd_tile_deps)),
            ]));

            // Drop original page blob now that SD fallback + HD tiles are stored
            let _ = std::mem::take(&mut page.blob);
        } else {
            res_fields = vec![
                (161, IonValue::Symbol(format_sid)),
                (162, IonValue::String(mime_str.into())),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(resource)),
            ];
            if let Some(t_ref) = thumb_res_ref {
                res_fields.push((214, t_ref));
            }
            res_fields.push((165, IonValue::String(format!("resource/rsrc{index}"))));
            let image_blob = std::mem::take(&mut page.blob);
            if image_blob.is_empty() {
                bail!("A prepared page had no image data.");
            }
            if !ctx.has_jpeg_rst_marker
                && format_sid == 285
                && (page.has_rst_marker
                    || matches!(
                        image_blob,
                        MediaBlob::Memory(ref bytes) if jpeg_scan_has_restart_marker(bytes)
                    ))
            {
                ctx.has_jpeg_rst_marker = true;
            }
            ctx.entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_id),
                payload: EntityPayload::RawBlob(image_blob),
            });
            ctx.contains.push(IonValue::Symbol(raw_id));
            res_deps.push(IonValue::Symbol(raw_id));
        }

        ctx.entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(res_fields)),
        });
        ctx.contains.push(IonValue::Symbol(resource));
        ctx.dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(resource)),
            (254, IonValue::List(res_deps)),
        ]));

        let done = index + 1;
        if pack_throttler.should_emit(done, total_pages) {
            progress(
                &format!("Building the comic · packing page {done} of {total_pages}"),
                pack_start + pack_span * (done as f32 / total_pages as f32),
            );
        }
    }
    Ok(())
}

/// Optional dedicated custom cover image resource (`e_cover`) when the user provided a custom cover.
pub(super) fn pack_custom_cover_resource(
    ctx: &mut ComicBuildCtx,
    options: &ComicKfxOptions,
) -> &'static str {
    if let Some(ref cov_bytes) = options.custom_cover_jpeg
        && !cov_bytes.is_empty()
        && let Some((cw, ch)) = image::ImageReader::new(std::io::Cursor::new(cov_bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
        && cw > 0
        && ch > 0
    {
        let cov_res_sid = ctx.symtab.intern("e_cover");
        let cov_loc = "resource/rsrc_cover.jpg";
        let cov_raw_sid = ctx.symtab.intern(cov_loc);
        if !ctx.has_jpeg_rst_marker && jpeg_scan_has_restart_marker(cov_bytes) {
            ctx.has_jpeg_rst_marker = true;
        }
        ctx.entities.push(KfxEntity {
            ftype: 164,
            fid: Some(cov_res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (165, IonValue::String(cov_loc.into())),
                (422, IonValue::dec_int(cw as i128)),
                (423, IonValue::dec_int(ch as i128)),
                (175, IonValue::Symbol(cov_res_sid)),
            ])),
        });
        ctx.entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(cov_raw_sid),
            payload: EntityPayload::RawBlob(MediaBlob::Memory(cov_bytes.clone())),
        });
        ctx.contains.push(IonValue::Symbol(cov_res_sid));
        ctx.contains.push(IonValue::Symbol(cov_raw_sid));
        ctx.dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(cov_res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(cov_raw_sid)])),
        ]));
        "e_cover"
    } else {
        "e0"
    }
}

/// Pre-render each `ComicTextPopup` in parallel into crisp 2x-supersampled editorial STIX Two
/// serif JPEG cards (`e_popup_{n}` -> `$164`/`$417`) in exact deterministic `(page_idx, popup_idx)` order
/// (matching Amazon `TargetPanelPopupTransformer` + KRF4 `OrdinalPageStateSet::parseRegion`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_and_pack_text_popups<F>(
    ctx: &mut ComicBuildCtx,
    options: &ComicKfxOptions,
    total_pages: usize,
    cancel: Option<&AtomicBool>,
    popup_start: f32,
    popup_span: f32,
    progress: &mut F,
) -> FxHashMap<(usize, usize), (u32, u32, u32)>
where
    F: FnMut(&str, f32),
{
    let popup_tasks: Vec<(usize, usize, &ComicTextPopup)> = options
        .page_annotations
        .iter()
        .take(total_pages)
        .enumerate()
        .flat_map(|(page_idx, ann)| {
            ann.popups
                .iter()
                .enumerate()
                .map(move |(popup_idx, popup)| (page_idx, popup_idx, popup))
        })
        .collect();
    let rendered_popups: Vec<Option<(Vec<u8>, u32, u32)>> = if popup_tasks.is_empty() {
        Vec::new()
    } else if popup_tasks.len() == 1 {
        progress(
            "Building the comic · rendering popup card (1 of 1)",
            popup_start,
        );
        let out = vec![render_popup_card_jpeg(popup_tasks[0].2)];
        progress(
            "Building the comic · rendering popup card (1 of 1)",
            popup_start + popup_span,
        );
        out
    } else {
        let popup_total = popup_tasks.len();
        progress(
            &format!("Building the comic · rendering popup cards (1 of {popup_total})"),
            popup_start,
        );
        let popup_workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2)
            .clamp(1, 16)
            .min(popup_total);
        type PopupSlot = Mutex<Option<Option<(Vec<u8>, u32, u32)>>>;
        let next_task = AtomicUsize::new(0);
        let popup_progress = ParallelProgress::new(popup_total, popup_workers);
        let task_slots: Vec<PopupSlot> = (0..popup_total).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            let tasks_ref = &popup_tasks;
            let next_ref = &next_task;
            let prog_ref = &popup_progress;
            let slots_ref = &task_slots;
            for _ in 0..popup_workers {
                scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let ti = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if ti >= tasks_ref.len() {
                            break;
                        }
                        let rendered = render_popup_card_jpeg(tasks_ref[ti].2);
                        if let Ok(mut g) = slots_ref[ti].lock() {
                            *g = Some(rendered);
                        }
                        prog_ref.inc();
                    }
                });
            }
            popup_progress.wait_and_report(cancel, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                progress(
                    &format!("Building the comic · rendering popup cards ({done} of {tot})"),
                    popup_start + popup_span * (done as f32 / tot as f32),
                );
            });
        });
        task_slots
            .into_iter()
            .map(|m| m.into_inner().ok().flatten().flatten())
            .collect()
    };

    let mut popup_card_resources: FxHashMap<(usize, usize), (u32, u32, u32)> = FxHashMap::default();
    let mut popup_res_counter: usize = 0;
    for ((page_idx, popup_idx, _), rendered) in popup_tasks.into_iter().zip(rendered_popups) {
        if let Some((card_jpg, card_w, card_h)) = rendered {
            let p_res_sid = ctx.symtab.intern(&format!("e_popup_{popup_res_counter}"));
            let p_loc = format!("resource/rsrc_popup_{popup_res_counter}.jpg");
            let p_raw_sid = ctx.symtab.intern(&p_loc);
            popup_res_counter += 1;
            ctx.entities.push(KfxEntity {
                ftype: 164,
                fid: Some(p_res_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(p_loc)),
                    (422, IonValue::dec_int(card_w as i128)),
                    (423, IonValue::dec_int(card_h as i128)),
                    (175, IonValue::Symbol(p_res_sid)),
                ])),
            });
            ctx.entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(p_raw_sid),
                payload: EntityPayload::RawBlob(MediaBlob::Memory(card_jpg)),
            });
            ctx.contains.push(IonValue::Symbol(p_res_sid));
            ctx.contains.push(IonValue::Symbol(p_raw_sid));
            ctx.dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(p_res_sid)),
                (254, IonValue::List(vec![IonValue::Symbol(p_raw_sid)])),
            ]));
            popup_card_resources.insert((page_idx, popup_idx), (p_res_sid, card_w, card_h));
        }
    }
    popup_card_resources
}
