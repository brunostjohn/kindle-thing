//! Non-comic book conversion pipeline (rich documents, EPUB, PDF reflow/print-replica, KFX, MOBI/AZW3).

use super::{
    convert::{ConversionOutcome, ConvertContext},
    cover::build_cover_thumbnails_once,
    inspect_mobi::verify_drm_free_mobi_file,
};
use anyhow::{Context, Result, bail};
use kt_core::{
    doc_format::detect_doc_format,
    fs_util::TempFileGuard,
    progress::{copy_file_with_progress, format_bytes_progress},
    settings::ColorProfile,
};
use kt_doc_formats::{
    doc_formats::compile_doc_to_kfx_with_overrides, mobi_kfx::compile_mobi_to_kfx_with_overrides,
};
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_kfx::kfx::{KfxContainer, resolve_asin_and_cde};
use kt_media::{covers::load_custom_cover_jpeg, images::check_cancelled};
use kt_metadata::resolve_series_kfx_metadata;
use kt_pdf::pdf_kfx::{
    compile_pdf_reflow_to_kfx_with_overrides, compile_pdf_to_kfx_with_overrides_and_cover,
};
use kt_sidecars::KindleSidecarBundle;
use std::fs;
use uuid::Uuid;

pub(super) fn convert_non_comic_source<F>(
    ctx: &ConvertContext<'_>,
    progress: &mut F,
) -> Result<ConversionOutcome>
where
    F: FnMut(&str, &str, f32),
{
    let job = ctx.job;
    let source = ctx.source;
    let folder = ctx.folder;
    let cancel = ctx.cancel;

    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let custom_cov_bytes = ctx
        .effective_custom_cover
        .and_then(|p| load_custom_cover_jpeg(p).ok());
    let override_css = job.typography.build_override_css();
    let (eff_title, eff_sort_title) = resolve_series_kfx_metadata(
        &job.title,
        &job.sort_title,
        &job.series,
        &job.series_index,
        job.series_title_format,
    );
    let overrides = EpubCompileOverrides {
        series: (!job.series.trim().is_empty()).then_some(job.series.trim()),
        series_index: (!job.series_index.trim().is_empty()).then_some(job.series_index.trim()),
        description: (!job.description.trim().is_empty()).then_some(job.description.trim()),
        publisher: (!job.publisher.trim().is_empty()).then_some(job.publisher.trim()),
        pub_date: (!job.pub_date.trim().is_empty()).then_some(job.pub_date.trim()),
        language: (!job.language.trim().is_empty()).then_some(job.language.trim()),
        tags: &job.tags,
        sort_title: eff_sort_title.as_deref(),
        author_sort: (!job.author_sort.trim().is_empty()).then_some(job.author_sort.trim()),
        custom_cover_jpeg: custom_cov_bytes.as_deref(),
        auto_generate_cover: job.auto_generate_covers,
        override_css: (!override_css.is_empty()).then_some(override_css.as_str()),
        auto_drop_caps: job.typography.drop_caps,
        generate_xray: job.generate_xray,
        generate_wordwise: job.generate_wordwise,
        wordwise_difficulty: job.wordwise_difficulty.clamp(1, 5),
        color_profile: job.color_profile.resolve(job.kindle_model),
        local_contrast: job.local_contrast,
    };

    let mut pending_cover_bytes: Option<Vec<u8>> = None;
    let mut pending_ui_cover_jpeg: Option<Vec<u8>> = None;
    let mut pending_sidecars: Option<KindleSidecarBundle> = None;
    let mut updated_cover: Option<String> = None;
    if let Some(ref bytes) = custom_cov_bytes {
        pending_cover_bytes = Some(bytes.clone());
        updated_cover = Some(folder.join("cover.jpg").to_string_lossy().into_owned());
    }
    check_cancelled(cancel)?;

    let (final_output, pending, pending_guard, result_hash, result_bytes, result_pages) =
        if detect_doc_format(source).is_some() {
            let final_output = folder.join("book.kfx");
            let pending = folder.join("book.pending.kfx");
            let pending_guard = TempFileGuard::new(pending.clone());
            let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
            let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
            check_cancelled(cancel)?;
            let (summary, sidecars) = compile_doc_to_kfx_with_overrides(
                source,
                &pending,
                &eff_title,
                &job.author,
                &identity,
                ctx.normalized_asin,
                &overrides,
                |msg, frac| {
                    progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                },
            )?;
            check_cancelled(cancel)?;
            pending_sidecars = Some(sidecars);
            (
                final_output,
                pending,
                pending_guard,
                summary.content_hash,
                summary.bytes,
                summary.pages,
            )
        } else {
            match ext.as_str() {
                "epub" => {
                    let final_output = folder.join("book.kfx");
                    let pending = folder.join("book.pending.kfx");
                    let pending_guard = TempFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
                    check_cancelled(cancel)?;
                    let (summary, sidecars) = compile_epub_to_kfx_with_overrides(
                        source,
                        &pending,
                        &eff_title,
                        &job.author,
                        &identity,
                        ctx.normalized_asin,
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                        },
                    )?;
                    check_cancelled(cancel)?;
                    pending_sidecars = Some(sidecars);
                    (
                        final_output,
                        pending,
                        pending_guard,
                        summary.content_hash,
                        summary.bytes,
                        summary.pages,
                    )
                }
                "pdf" => {
                    let final_output = folder.join("book.kfx");
                    let pending = folder.join("book.pending.kfx");
                    let pending_guard = TempFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
                    check_cancelled(cancel)?;
                    let reflow_result = if job.pdf_reflow {
                        compile_pdf_reflow_to_kfx_with_overrides(
                            source,
                            &pending,
                            &eff_title,
                            &job.author,
                            &identity,
                            ctx.normalized_asin,
                            &overrides,
                            |msg, frac| {
                                progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                            },
                        )
                        .ok()
                    } else {
                        None
                    };
                    if let Some((summary, sidecars)) = reflow_result {
                        check_cancelled(cancel)?;
                        pending_sidecars = Some(sidecars);
                        (
                            final_output,
                            pending,
                            pending_guard,
                            summary.content_hash,
                            summary.bytes,
                            summary.pages,
                        )
                    } else {
                        check_cancelled(cancel)?;
                        let (summary, extracted_pdf_cov) =
                            compile_pdf_to_kfx_with_overrides_and_cover(
                                source,
                                &pending,
                                &eff_title,
                                &job.author,
                                &identity,
                                ctx.normalized_asin,
                                &overrides,
                                custom_cov_bytes.is_none(),
                                |msg, frac| {
                                    progress("converting", msg, 0.03 + 0.93 * frac.clamp(0.0, 1.0));
                                },
                            )?;
                        let pdf_cov_slice: Option<&[u8]> =
                            custom_cov_bytes.as_deref().or(extracted_pdf_cov.as_deref());
                        check_cancelled(cancel)?;
                        if let Some(cov_bytes) = pdf_cov_slice {
                            progress("converting", "Generating cover thumbnail sidecar…", 0.97);
                            let synthetic_pdf_id = Uuid::parse_str(&identity)
                                .unwrap_or(job_uuid)
                                .simple()
                                .to_string()
                                .to_uppercase();
                            let (eff_asin, eff_cde) = resolve_asin_and_cde(
                                ctx.normalized_asin,
                                synthetic_pdf_id,
                                "EBOK",
                                "PDOC",
                            );
                            if custom_cov_bytes.is_some() {
                                let (sidecars, ui_thumb) = build_cover_thumbnails_once(
                                    cov_bytes,
                                    &eff_asin,
                                    eff_cde,
                                    overrides.color_profile,
                                    overrides.local_contrast,
                                );
                                if let Some(thumb_jpg) = ui_thumb {
                                    pending_ui_cover_jpeg = Some(thumb_jpg);
                                    pending_cover_bytes = None;
                                }
                                pending_sidecars = Some(sidecars);
                            } else {
                                let (sidecars, _) = build_cover_thumbnails_once(
                                    cov_bytes,
                                    &eff_asin,
                                    eff_cde,
                                    overrides.color_profile,
                                    overrides.local_contrast,
                                );
                                pending_sidecars = Some(sidecars);
                            }
                        }
                        (
                            final_output,
                            pending,
                            pending_guard,
                            summary.content_hash,
                            summary.bytes,
                            summary.pages,
                        )
                    }
                }
                "kfx" => {
                    progress("converting", "Checking KFX structure…", 0.15);
                    let (kfx_meta, kfx_cover) = KfxContainer::inspect_file(source)?;
                    check_cancelled(cancel)?;
                    let cov_bytes = custom_cov_bytes
                        .as_deref()
                        .or_else(|| kfx_cover.as_ref().map(|(_, b)| b.as_slice()));
                    if let Some(cov_bytes) = cov_bytes
                        && !kfx_meta.asin.is_empty()
                    {
                        progress("converting", "Generating cover thumbnail sidecar…", 0.35);
                        let cde = if kfx_meta.cde_content_type.is_empty() {
                            "PDOC"
                        } else {
                            &kfx_meta.cde_content_type
                        };
                        let (sidecars, _) = build_cover_thumbnails_once(
                            cov_bytes,
                            &kfx_meta.asin,
                            cde,
                            ColorProfile::Standard,
                            false,
                        );
                        pending_sidecars = Some(sidecars);
                    }
                    check_cancelled(cancel)?;
                    let final_output = folder.join("book.kfx");
                    let pending = folder.join("book.pending.kfx");
                    let pending_guard = TempFileGuard::new(pending.clone());
                    progress("converting", "Staging KFX book…", 0.50);
                    let result_bytes =
                        copy_file_with_progress(source, &pending, cancel, |written, total| {
                            let frac = if total > 0 {
                                (written as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            let label = format_bytes_progress("Staging KFX book", written, total);
                            progress("converting", &label, 0.50 + 0.47 * frac);
                        })?;
                    (
                        final_output,
                        pending,
                        pending_guard,
                        ctx.fingerprint.to_owned(),
                        result_bytes,
                        0,
                    )
                }
                "mobi" | "azw3" | "azw" | "prc" => {
                    progress("converting", "Checking DRM-free Kindle book…", 0.10);
                    verify_drm_free_mobi_file(source)?;
                    check_cancelled(cancel)?;
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
                    let pending_kfx = folder.join("book.pending.kfx");
                    if let Ok((summary, sidecars)) = compile_mobi_to_kfx_with_overrides(
                        source,
                        &pending_kfx,
                        &eff_title,
                        &job.author,
                        &identity,
                        ctx.normalized_asin,
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.12 + 0.85 * frac.clamp(0.0, 1.0));
                        },
                    ) {
                        let final_output = folder.join("book.kfx");
                        let pending_guard = TempFileGuard::new(pending_kfx.clone());
                        check_cancelled(cancel)?;
                        pending_sidecars = Some(sidecars);
                        (
                            final_output,
                            pending_kfx,
                            pending_guard,
                            summary.content_hash,
                            summary.bytes,
                            0,
                        )
                    } else {
                        let _ = fs::remove_file(&pending_kfx);
                        check_cancelled(cancel)?;
                        let final_output = folder.join(format!("book.{ext}"));
                        let pending = folder.join(format!("book.pending.{ext}"));
                        let pending_guard = TempFileGuard::new(pending.clone());
                        progress("converting", "Staging Kindle book…", 0.50);
                        let result_bytes =
                            copy_file_with_progress(source, &pending, cancel, |written, total| {
                                let frac = if total > 0 {
                                    (written as f32 / total as f32).clamp(0.0, 1.0)
                                } else {
                                    1.0
                                };
                                let label =
                                    format_bytes_progress("Staging Kindle book", written, total);
                                progress("converting", &label, 0.50 + 0.47 * frac);
                            })?;
                        (
                            final_output,
                            pending,
                            pending_guard,
                            ctx.fingerprint.to_owned(),
                            result_bytes,
                            0,
                        )
                    }
                }
                _ => bail!("Unsupported book format: .{ext}"),
            }
        };

    if final_output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("kfx"))
        && result_bytes >= kt_kfx::kfx::KINDLE_KFX_HARD_MAX_BYTES
    {
        bail!(
            "This KFX file is {} (above Kindle's 2 GB 32-bit KFX limit). For large PDFs, switch PDF mode to Comic (which auto-splits into Kindle-safe volumes) or split the source first.",
            kt_core::fs_util::human_bytes(result_bytes)
        );
    }

    Ok(ConversionOutcome {
        final_output,
        pending,
        pending_guard,
        result_hash,
        result_bytes,
        result_pages,
        result_title: eff_title,
        cover: updated_cover,
        img_src: None,
        img_out: None,
        pending_cover_bytes,
        pending_ui_cover_jpeg,
        pending_sidecars,
        pending_extra_volumes: Vec::new(),
        split_notice: None,
    })
}
