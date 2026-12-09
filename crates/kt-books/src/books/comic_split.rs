//! Zero-reprocess automatic KFX volume partitioning for oversized comics (`> 2 GiB`).
//!
//! Amazon Kindle userspace (`scanner`, `libKindleEinkYJExtractorShared.so`, `libYJSDK-shared.so`,
//! `KPPMainAppV2`) ships as 32-bit `armhf` using 32-bit `off_t`, so single `.kfx` files at or
//! above `2 GiB` (`i32::MAX`) fail `stat()`/`open()`/`fseek()` with `EOVERFLOW`.
//!
//! After Stage 1 prepares every comic page into `pages.spool`, this module computes exact per-page
//! KFX byte costs in O(N). When the total would exceed Kindle's safe single-volume threshold
//! (`1.90 GiB` by default), it partitions the already-prepared pages cleanly along chapter /
//! facing-spread boundaries and streams multiple Kindle-safe `.kfx` volumes straight out of the
//! shared spool with zero image re-decoding or reprocessing.

use super::{
    convert::{ConversionOutcome, ConvertContext, PendingExtraVolume},
    cover::build_cover_thumbnails_once,
};
use anyhow::{Context, Result, bail};
use kt_core::{
    fs_util::{TempFileGuard, clean_path, human_bytes},
    settings::ColorProfile,
};
use kt_kfx::{
    kfx::{
        KINDLE_KFX_HARD_MAX_BYTES, KINDLE_KFX_SAFE_TARGET_BYTES, KINDLE_KFX_SPLIT_BUDGET_BYTES,
        resolve_asin_and_cde,
    },
    kfx_comic::{
        ComicKfxOptions, ComicPageAnnotations, SpreadSide, write_comic_kfx_with_options_cancellable,
    },
};
use kt_media::{
    images::{MediaSpool, PreparedPage, check_cancelled},
    tiles::PrecomputedPageAssets,
};
use std::{ops::Range, sync::Mutex};
use uuid::Uuid;

/// Per-page Ion entity, index-table, symbol-table, and ENTY framing overhead estimate.
const PER_PAGE_KFX_OVERHEAD_BYTES: u64 = 6 * 1024;
/// Extra overhead per HDV tile (ENTY header + 24B index + symbol string + Ion list entry).
const PER_HDV_TILE_OVERHEAD_BYTES: u64 = 256;

/// Estimate the exact byte contribution of each prepared page inside a KFX container.
pub(super) fn estimate_page_kfx_costs(
    pages: &[PreparedPage],
    precomputed: &[PrecomputedPageAssets],
) -> Vec<u64> {
    pages
        .iter()
        .enumerate()
        .map(|(i, page)| {
            let pre = precomputed.get(i);
            let (media_bytes, tile_count) =
                if let Some(hdv) = pre.and_then(|p| p.hdv_tiles.as_ref()) {
                    let tiles: u64 = hdv.rows.iter().map(|r| r.len() as u64).sum();
                    (hdv.total_bytes(), tiles)
                } else {
                    (page.blob.len().max(page.bytes), 0)
                };
            let thumb_bytes = pre
                .and_then(|p| p.thumbnail_jpeg.as_ref())
                .map_or(0, |(b, _, _)| b.len());
            media_bytes
                .saturating_add(thumb_bytes)
                .saturating_add(PER_PAGE_KFX_OVERHEAD_BYTES)
                .saturating_add(tile_count.saturating_mul(PER_HDV_TILE_OVERHEAD_BYTES))
        })
        .collect()
}

/// Fixed container overhead reserve scaled to the target volume budget (up to 16 MiB at 1.9 GiB).
fn container_overhead_bytes(target_bytes: u64, custom_cover_bytes: u64) -> u64 {
    let scaled = (target_bytes / 128).clamp(8 * 1024, 16 * 1024 * 1024);
    scaled.saturating_add(custom_cover_bytes)
}

/// Partition `pages` into contiguous Kindle-safe ranges whose estimated KFX sizes stay within
/// `part_budget`, preferring chapter boundaries (`page.chapter.is_some()`) and never splitting a
/// `SpreadSide::Left` + `SpreadSide::Right` facing-page pair when avoidable.
pub(super) fn partition_pages_for_kfx_volumes(
    pages: &[PreparedPage],
    page_costs: &[u64],
    annotations: &[ComicPageAnnotations],
    part_budget: u64,
    fixed_overhead: u64,
) -> Vec<Range<usize>> {
    let n = pages.len();
    if n <= 1 {
        return std::iter::once(0..n).collect();
    }
    let payload_budget = part_budget.saturating_sub(fixed_overhead).max(1);
    let total_payload: u64 = page_costs.iter().copied().sum();
    if total_payload <= payload_budget {
        return std::iter::once(0..n).collect();
    }

    let est_parts = total_payload.div_ceil(payload_budget).max(2);
    let mut ranges = Vec::with_capacity(est_parts as usize + 1);
    let mut start = 0usize;
    let mut remaining_payload = total_payload;

    while start < n {
        let remaining_parts = remaining_payload.div_ceil(payload_budget).max(1);
        if remaining_parts == 1 && remaining_payload <= payload_budget {
            ranges.push(start..n);
            break;
        }
        // Balance remaining payload across the remaining parts so a 2.2 GiB comic splits evenly
        // into two ~1.1 GiB volumes rather than [1.85 GiB, 0.35 GiB].
        let ideal_target = (remaining_payload / remaining_parts).min(payload_budget);
        let soft_min = (ideal_target.saturating_mul(72) / 100).max(1);

        let mut acc = 0u64;
        let mut end = start;
        let mut best_chapter: Option<(usize, u64)> = None;
        let mut balanced_cut: Option<usize> = None;

        while end < n {
            let cost = page_costs[end];
            if end > start && acc.saturating_add(cost) > payload_budget {
                break;
            }
            if end > start
                && acc >= soft_min
                && pages[end].chapter.is_some()
                && best_chapter.is_none_or(|(_, prev_dist)| acc.abs_diff(ideal_target) < prev_dist)
            {
                best_chapter = Some((end, acc.abs_diff(ideal_target)));
            }
            acc = acc.saturating_add(cost);
            end += 1;
            if balanced_cut.is_none() && acc >= ideal_target && end < n {
                balanced_cut = Some(end);
            }
        }

        let mut cut = if end == n {
            n
        } else if let Some((ch_idx, _)) = best_chapter {
            ch_idx
        } else if let Some(bal_idx) = balanced_cut {
            // Only take the balanced cut if the remaining payload still fits in `remaining_parts - 1`.
            let bal_sum: u64 = page_costs[start..bal_idx].iter().copied().sum();
            let rem_after = remaining_payload.saturating_sub(bal_sum);
            if rem_after <= payload_budget.saturating_mul(remaining_parts - 1) {
                bal_idx
            } else {
                end
            }
        } else {
            end
        };

        // Never split right between an explicit Left + Right facing-page spread if avoidable.
        if cut < n
            && cut > start + 1
            && annotations
                .get(cut - 1)
                .is_some_and(|a| a.spread_side == Some(SpreadSide::Left))
            && annotations
                .get(cut)
                .is_some_and(|a| a.spread_side == Some(SpreadSide::Right))
        {
            cut -= 1;
        }
        cut = cut.max(start + 1).min(n);

        let chunk_cost: u64 = page_costs[start..cut].iter().copied().sum();
        remaining_payload = remaining_payload.saturating_sub(chunk_cost);
        ranges.push(start..cut);
        start = cut;
    }

    ranges
}

pub(super) struct ComicWriteArgs<'a> {
    pub(super) ctx: &'a ConvertContext<'a>,
    pub(super) pages: &'a mut [PreparedPage],
    pub(super) precomputed: &'a mut [PrecomputedPageAssets],
    pub(super) spool: &'a Mutex<MediaSpool>,
    pub(super) eff_title: String,
    pub(super) comic_opts: ComicKfxOptions,
    pub(super) custom_cov_bytes: Option<Vec<u8>>,
    pub(super) img_src: Option<u64>,
    pub(super) img_out: Option<u64>,
}

/// Write either a single `.kfx` (normal path) or automatically partition an oversized (`> 2 GiB`)
/// comic straight out of the already-prepared `pages.spool` into multiple Kindle-safe `.kfx`
/// volumes (`<= 1.90 GiB` each) with zero image reprocessing.
pub(super) fn write_single_or_split_comic_kfx<F>(
    args: ComicWriteArgs<'_>,
    progress: &mut F,
) -> Result<ConversionOutcome>
where
    F: FnMut(&str, &str, f32),
{
    let ComicWriteArgs {
        ctx,
        pages,
        precomputed,
        spool,
        eff_title,
        comic_opts,
        custom_cov_bytes,
        img_src,
        img_out,
    } = args;
    let job = ctx.job;
    let folder = ctx.folder;
    let cancel = ctx.cancel;
    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;

    let trigger_limit = job
        .max_kfx_bytes
        .unwrap_or(KINDLE_KFX_SAFE_TARGET_BYTES)
        .min(KINDLE_KFX_HARD_MAX_BYTES.saturating_sub(1024 * 1024));
    let part_budget = if job.max_kfx_bytes.is_some() {
        trigger_limit
    } else {
        KINDLE_KFX_SPLIT_BUDGET_BYTES
    };
    let custom_cov_len = custom_cov_bytes.as_ref().map_or(0, |b| b.len() as u64);
    let fixed_overhead = container_overhead_bytes(part_budget, custom_cov_len);
    let page_costs = estimate_page_kfx_costs(pages, precomputed);
    let est_total_bytes = fixed_overhead.saturating_add(page_costs.iter().copied().sum());

    let ranges = if pages.len() > 1 && est_total_bytes > trigger_limit {
        partition_pages_for_kfx_volumes(
            pages,
            &page_costs,
            &comic_opts.page_annotations,
            part_budget,
            fixed_overhead,
        )
    } else {
        std::iter::once(0..pages.len()).collect()
    };

    let cover_path = folder.join("cover.jpg");
    if ranges.len() == 1 {
        let cover_bytes = match custom_cov_bytes.as_ref() {
            Some(bytes) => bytes.clone(),
            None => pages[0].blob.read_bytes()?,
        };
        let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
        let synthetic_comic_id = Uuid::parse_str(&identity)
            .unwrap_or(job_uuid)
            .simple()
            .to_string()
            .to_uppercase();
        let (eff_asin, eff_cde) =
            resolve_asin_and_cde(ctx.normalized_asin, synthetic_comic_id, "EBOK", "PDOC");
        check_cancelled(cancel)?;
        progress("converting", "Preparing cover & Kindle thumbnail…", 0.70);
        let (sidecar_bundle, ui_thumb) = build_cover_thumbnails_once(
            &cover_bytes,
            &eff_asin,
            eff_cde,
            ColorProfile::Standard,
            false,
        );
        let (pending_ui_cover_jpeg, pending_cover_bytes) = if let Some(thumb_jpg) = ui_thumb {
            (Some(thumb_jpg), None)
        } else {
            (None, Some(cover_bytes))
        };

        check_cancelled(cancel)?;
        let final_output = folder.join("book.kfx");
        let pending = folder.join("book.pending.kfx");
        let pending_guard = TempFileGuard::new(pending.clone());
        let summary = write_comic_kfx_with_options_cancellable(
            pages,
            &pending,
            &eff_title,
            &job.author,
            &job.direction,
            &identity,
            ctx.normalized_asin,
            &comic_opts,
            Some(precomputed),
            Some(spool),
            cancel,
            |msg, frac| {
                progress("converting", msg, 0.70 + 0.28 * frac.clamp(0.0, 1.0));
            },
        )?;
        if summary.bytes >= KINDLE_KFX_HARD_MAX_BYTES {
            bail!(
                "The converted KFX file is {} (above Kindle's 2 GB 32-bit KFX limit). Split the source into smaller volumes before converting.",
                human_bytes(summary.bytes)
            );
        }
        return Ok(ConversionOutcome {
            final_output,
            pending,
            pending_guard,
            result_hash: summary.content_hash,
            result_bytes: summary.bytes,
            result_pages: summary.pages,
            result_title: eff_title,
            cover: Some(cover_path.to_string_lossy().into_owned()),
            img_src,
            img_out,
            pending_cover_bytes,
            pending_ui_cover_jpeg,
            pending_sidecars: Some(sidecar_bundle),
            pending_extra_volumes: Vec::new(),
            split_notice: None,
        });
    }

    // Multi-volume Kindle-safe auto-split directly from the shared Stage 1 spool.
    let total_parts = ranges.len();
    progress(
        "converting",
        &format!("Large comic (> 2 GB) · splitting into {total_parts} Kindle-safe volumes…"),
        0.70,
    );

    let mut primary_final = folder.join("book.kfx");
    let mut primary_pending = folder.join("book.pending.kfx");
    let mut primary_guard: Option<TempFileGuard> = None;
    let mut primary_hash = String::new();
    let mut primary_bytes = 0u64;
    let mut primary_pages = 0usize;
    let mut primary_title = String::new();
    let mut primary_ui_cover: Option<Vec<u8>> = None;
    let mut primary_cover_bytes: Option<Vec<u8>> = None;
    let mut primary_sidecars = None;
    let mut extra_volumes: Vec<PendingExtraVolume> = Vec::with_capacity(total_parts - 1);
    let mut total_kfx_bytes = 0u64;

    for (part_idx, range) in ranges.into_iter().enumerate() {
        check_cancelled(cancel)?;
        let part_num = part_idx + 1;
        let part_title = format!("{eff_title} (Part {part_num} of {total_parts})");
        let part_identity = Uuid::new_v5(
            &job_uuid,
            format!("{}:part:{part_num}:{total_parts}", ctx.fingerprint).as_bytes(),
        )
        .to_string();
        let part_pdoc_id = Uuid::parse_str(&part_identity)
            .unwrap_or(job_uuid)
            .simple()
            .to_string()
            .to_uppercase();

        let part_custom_cov = (part_idx == 0).then(|| custom_cov_bytes.clone()).flatten();
        let part_cover_raw = match part_custom_cov.as_ref() {
            Some(bytes) => bytes.clone(),
            None => {
                let first_page = &pages[range.start];
                if !first_page.blob.is_empty() {
                    first_page.blob.read_bytes()?
                } else if let Some(sd_blob) = precomputed
                    .get(range.start)
                    .and_then(|p| p.hdv_tiles.as_ref())
                    .map(|t| &t.sd_fallback.0)
                {
                    sd_blob.read_bytes()?
                } else {
                    Vec::new()
                }
            }
        };
        let (part_sidecars, part_ui_thumb) = build_cover_thumbnails_once(
            &part_cover_raw,
            &part_pdoc_id,
            "PDOC",
            ColorProfile::Standard,
            false,
        );

        let mut part_opts = comic_opts.clone();
        part_opts.custom_cover_jpeg = part_custom_cov;
        part_opts.page_annotations = if comic_opts.page_annotations.is_empty() {
            Vec::new()
        } else {
            let ann_end = range.end.min(comic_opts.page_annotations.len());
            if range.start < ann_end {
                comic_opts.page_annotations[range.start..ann_end].to_vec()
            } else {
                Vec::new()
            }
        };

        let (part_final, part_pending) = if part_idx == 0 {
            (folder.join("book.kfx"), folder.join("book.pending.kfx"))
        } else {
            (
                folder.join(format!("part-{part_num:02}.kfx")),
                folder.join(format!("part-{part_num:02}.pending.kfx")),
            )
        };
        let part_guard = TempFileGuard::new(part_pending.clone());
        let p_start = 0.70 + 0.28 * (part_idx as f32 / total_parts as f32);
        let p_span = 0.28 / total_parts as f32;
        let part_pages_slice = &mut pages[range.clone()];
        let part_pre_slice = &mut precomputed[range];
        // Split parts always receive unique synthetic PDOC IDs (`asin = None`) so they never
        // collide on the same `cdeKey` in Kindle's library and always extract their own cover.
        let summary = write_comic_kfx_with_options_cancellable(
            part_pages_slice,
            &part_pending,
            &part_title,
            &job.author,
            &job.direction,
            &part_identity,
            None,
            &part_opts,
            Some(part_pre_slice),
            Some(spool),
            cancel,
            |msg, frac| {
                progress(
                    "converting",
                    &format!("Part {part_num}/{total_parts} · {msg}"),
                    p_start + p_span * frac.clamp(0.0, 1.0),
                );
            },
        )?;
        if summary.bytes >= KINDLE_KFX_HARD_MAX_BYTES {
            bail!(
                "Part {part_num} of {total_parts} still exceeded Kindle's 2 GB KFX limit ({}). Try enabling compression or splitting the source archive.",
                human_bytes(summary.bytes)
            );
        }
        total_kfx_bytes = total_kfx_bytes.saturating_add(summary.bytes);

        if part_idx == 0 {
            primary_final = part_final;
            primary_pending = part_pending;
            primary_guard = Some(part_guard);
            primary_hash = summary.content_hash;
            primary_bytes = summary.bytes;
            primary_pages = summary.pages;
            primary_title = part_title;
            if let Some(ui) = part_ui_thumb {
                primary_ui_cover = Some(ui);
            } else {
                primary_cover_bytes = Some(part_cover_raw);
            }
            primary_sidecars = Some(part_sidecars);
        } else {
            let part_sidecars_dir = folder.join(format!("sidecars_part_{part_num:02}"));
            extra_volumes.push(PendingExtraVolume {
                final_output: clean_path(part_final),
                pending: part_pending,
                pending_guard: part_guard,
                sha256: summary.content_hash,
                bytes: summary.bytes,
                pages: summary.pages,
                title: part_title,
                sidecars_dir: part_sidecars_dir,
                sidecars: part_sidecars,
            });
        }
    }

    let split_notice = format!(
        "\"{eff_title}\" exceeded Kindle's 2 GB single-KFX limit and was split into {total_parts} Kindle-safe volumes ({} total).",
        human_bytes(total_kfx_bytes)
    );
    Ok(ConversionOutcome {
        final_output: primary_final,
        pending: primary_pending,
        pending_guard: primary_guard.expect("multi-volume split always produces Part 1"),
        result_hash: primary_hash,
        result_bytes: primary_bytes,
        result_pages: primary_pages,
        result_title: primary_title,
        cover: Some(cover_path.to_string_lossy().into_owned()),
        img_src,
        img_out,
        pending_cover_bytes: primary_cover_bytes,
        pending_ui_cover_jpeg: primary_ui_cover,
        pending_sidecars: primary_sidecars,
        pending_extra_volumes: extra_volumes,
        split_notice: Some(split_notice),
    })
}
