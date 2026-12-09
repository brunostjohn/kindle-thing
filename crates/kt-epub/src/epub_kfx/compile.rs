use super::builder::EpubBuilder;
use super::finalize::finalize_draft_chapter;
use super::opf::{
    apply_metadata_overrides, compile_fixed_layout_route, load_css_cache,
    parse_opf_manifest_and_spine, parse_opf_navigation,
};
use super::packager::build_reflowable_container;
use super::pipeline::{parse_spine_chapters, transcode_referenced_images};
use super::style_key::StyleKey;
use super::types::{ChapterSection, StoryItem};
use crate::dictionary::{compile_dictionary_epub_to_kfx, is_dictionary_epub_opf};
use crate::epub_rich::{load_embedded_fonts, parse_opf_rich_metadata};
use anyhow::{Context, Result, bail};
use kt_core::progress::{ProgressThrottler, format_bytes_progress};
use kt_core::settings::ColorProfile;
use kt_core::zip_util::read_zip_entry;
use kt_kfx::kfx::{ValidationSummary, resolve_asin_and_cde};
use kt_media::covers::generate_typographic_cover_jpeg;
use kt_media::images::{MediaSpool, enhance_embedded_cover_bytes};
use kt_sidecars::{
    KindleSidecarBundle, SidecarOptions, generate_sidecar_bundle,
    generate_sidecar_bundle_from_pid_runs_with_progress,
};
use std::{collections::BTreeSet, fs::File, io::Read, path::Path};
use uuid::Uuid;

// ============================================================================
// Pure-Rust EPUB → Reflowable KFX Compiler
// ============================================================================

#[derive(Clone, Copy, Debug)]
pub struct EpubCompileOverrides<'a> {
    pub series: Option<&'a str>,
    pub series_index: Option<&'a str>,
    pub description: Option<&'a str>,
    pub publisher: Option<&'a str>,
    pub pub_date: Option<&'a str>,
    pub language: Option<&'a str>,
    pub tags: &'a [String],
    pub sort_title: Option<&'a str>,
    pub author_sort: Option<&'a str>,
    pub custom_cover_jpeg: Option<&'a [u8]>,
    pub auto_generate_cover: bool,
    pub override_css: Option<&'a str>,
    pub auto_drop_caps: bool,
    pub generate_xray: bool,
    pub generate_wordwise: bool,
    pub wordwise_difficulty: u8,
    pub color_profile: ColorProfile,
    pub local_contrast: bool,
}

impl Default for EpubCompileOverrides<'_> {
    fn default() -> Self {
        Self {
            series: None,
            series_index: None,
            description: None,
            publisher: None,
            pub_date: None,
            language: None,
            tags: &[],
            sort_title: None,
            author_sort: None,
            custom_cover_jpeg: None,
            auto_generate_cover: false,
            override_css: None,
            auto_drop_caps: false,
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: 5,
            color_profile: ColorProfile::Standard,
            local_contrast: false,
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_epub_to_kfx_with_sidecars<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    compile_epub_to_kfx_with_overrides(
        epub_path,
        output,
        title,
        author,
        identity,
        asin,
        &EpubCompileOverrides::default(),
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_epub_to_kfx_with_overrides<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    mut progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    progress("Opening EPUB archive", 0.02);
    let file = File::open(epub_path)
        .with_context(|| format!("Couldn't open EPUB {}", epub_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    // Check DRM
    if let Ok(mut enc_file) = archive.by_name("META-INF/encryption.xml") {
        let mut enc_xml = String::new();
        let _ = enc_file.read_to_string(&mut enc_xml);
        if enc_xml.contains("EncryptedData")
            && !enc_xml.contains("http://www.idpf.org/2008/embedding")
            && !enc_xml.contains("http://ns.adobe.com/pdf/enc#RC")
        {
            bail!("DRM-protected books are not supported.");
        }
    }

    // Read container.xml -> OPF path
    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")
        .context("Invalid EPUB: missing META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;
    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Invalid EPUB: missing OPF rootfile path"))?
        .to_owned();

    let mut opf_xml = String::new();
    archive
        .by_name(&opf_path)
        .with_context(|| format!("Invalid EPUB: missing {opf_path}"))?
        .read_to_string(&mut opf_xml)?;
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF")?;

    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (eff_asin, eff_cde) = resolve_asin_and_cde(asin, synthetic_id, "EBOK", "PDOC");

    // Auto-route native Kindle Dictionary EPUBs
    if is_dictionary_epub_opf(&opf_doc) {
        drop(archive);
        let summary = compile_dictionary_epub_to_kfx(
            epub_path,
            output,
            title,
            author,
            identity,
            asin,
            |msg, frac| progress(msg, 0.03 + 0.92 * frac.clamp(0.0, 1.0)),
        )?;
        progress("Generating cover thumbnail sidecar", 0.96);
        let sidecars = generate_sidecar_bundle(
            "book",
            &eff_asin,
            eff_cde,
            overrides.custom_cover_jpeg.filter(|b| !b.is_empty()),
            &[],
        );
        progress("Kindle Dictionary ready", 1.0);
        return Ok((summary, sidecars));
    }

    // Parse rich OPF metadata (publisher, description, issue_date, illustrator, pronunciations, series, fixed-layout)
    let mut rich_meta = parse_opf_rich_metadata(&opf_doc);
    apply_metadata_overrides(&mut rich_meta, overrides);

    // Auto-route Fixed-Layout / Pre-paginated EPUBs (with Region Magnification, spreads & dual reading orders)
    if rich_meta.is_fixed_layout {
        return compile_fixed_layout_route(
            archive,
            &opf_doc,
            &opf_path,
            &rich_meta,
            epub_path,
            output,
            title,
            author,
            identity,
            asin,
            &eff_asin,
            eff_cde,
            overrides,
            &mut progress,
        );
    }

    let opf =
        parse_opf_manifest_and_spine(&mut archive, &opf_doc, &opf_path, &rich_meta, overrides)?;

    progress("Reading metadata, TOC, page list & landmarks", 0.06);
    let nav = parse_opf_navigation(
        &mut archive,
        &opf_doc,
        &opf_path,
        opf.nav_href.as_deref(),
        opf.ncx_href.as_deref(),
    );

    let (css_cache, override_sheet) = load_css_cache(
        &mut archive,
        opf.manifest_css_paths,
        overrides.override_css,
        &mut progress,
    );

    let mut cover_raw_bytes = if let Some(custom) = overrides.custom_cover_jpeg
        && !custom.is_empty()
    {
        Some(custom.to_vec())
    } else {
        opf.cover_zip_path
            .as_deref()
            .and_then(|p| read_zip_entry(&mut archive, p))
    };
    let mut using_override_cover = overrides.custom_cover_jpeg.is_some_and(|b| !b.is_empty());
    if cover_raw_bytes.is_none() && overrides.auto_generate_cover {
        let badge = rich_meta.series_name.as_deref().map(|s| {
            if let Some(ref pos) = rich_meta.series_position {
                format!("{s} · #{pos}")
            } else {
                s.to_owned()
            }
        });
        if let Ok(generated) = generate_typographic_cover_jpeg(title, author, badge.as_deref()) {
            cover_raw_bytes = Some(generated);
            using_override_cover = true;
        }
    }
    // Enhance embedded cover once (ICC -> sRGB, border trim, linear Lanczos3, Kaleido 3 / Clarity,
    // 4:4:4 baseline JPEG) so BOTH the in-book KFX cover and the Kindle lockscreen thumbnail shine.
    if (overrides.color_profile.is_boosted() || overrides.local_contrast)
        && let Some(raw_cov) = cover_raw_bytes.as_deref()
        && let Ok((enhanced, _, _)) =
            enhance_embedded_cover_bytes(raw_cov, overrides.color_profile, overrides.local_contrast)
    {
        cover_raw_bytes = Some(enhanced);
    }

    // Build sections, images, targets, headings, KVG paths, fonts, and chapter text
    let mut spool = MediaSpool::new(output.with_extension("media.spool"));
    let mut builder = EpubBuilder::new(&mut spool);

    // Optional cover section (c0) — reuse already-read `cover_raw_bytes` without re-reading ZIP.
    let mut cover_res_name: Option<String> = None;
    let mut cover_template_eid: Option<i64> = None;
    let registered_cover = if using_override_cover {
        cover_raw_bytes
            .as_deref()
            .and_then(|raw| builder.register_raw_image("__custom_cover__.jpg", raw.to_vec()))
    } else if let (Some(cov_path), Some(raw)) =
        (opf.cover_zip_path.as_deref(), cover_raw_bytes.as_deref())
    {
        builder.register_raw_image(cov_path, raw.to_vec())
    } else {
        None
    };
    if let Some((res_name, w, h)) = registered_cover {
        let tpl_eid = builder.alloc_eid();
        let img_eid = builder.alloc_eid();
        let mut used = BTreeSet::new();
        used.insert(res_name.clone());
        let sec_idx = builder.sections.len();
        builder.sections.push(ChapterSection {
            sec_name: format!("c{sec_idx}"),
            story_name: format!("l{sec_idx}"),
            template_eid: tpl_eid,
            cover_dims: Some((w, h)),
            items: vec![StoryItem::Image {
                eid: img_eid,
                res_name: res_name.clone(),
                alt: String::new(),
                style: StyleKey {
                    font_size_milli: 1000,
                    line_height_milli: 1000,
                    ..Default::default()
                },
                pan_zoom: false,
            }],
            used_resources: used,
            illustrated_triggers: Vec::new(),
            body_writing_mode_sid: None,
        });
        cover_res_name = Some(res_name);
        cover_template_eid = Some(tpl_eid);
    }

    let max_workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 12);
    let mut extra_zips: Vec<zip::ZipArchive<File>> = Vec::new();

    // Phase 1: Parse spine XHTML documents into Send `DraftChapter` ASTs (parallel when >= 4 chapters).
    let drafts = parse_spine_chapters(
        epub_path,
        &opf.spine_files,
        &mut archive,
        &mut extra_zips,
        &css_cache,
        override_sheet.as_ref(),
        overrides.auto_drop_caps,
        max_workers,
        &mut progress,
    )?;
    drop(override_sheet);
    drop(css_cache);

    // Phase 2: Collect unique embedded image paths in deterministic chapter + encounter order
    // and decode/transcode in parallel (bounded by DecodeBudget) before storing in MediaSpool.
    transcode_referenced_images(
        epub_path,
        &drafts,
        &mut builder,
        &mut archive,
        &mut extra_zips,
        max_workers,
        &mut progress,
    )?;
    drop(extra_zips);

    // Phase 3: Fast deterministic sequential EID assignment, target registration & KVG path merging.
    let draft_total = drafts.len().max(1);
    let mut finalize_throttler = ProgressThrottler::default_cadence();
    for (idx, draft_opt) in drafts.into_iter().enumerate() {
        let done = idx + 1;
        if finalize_throttler.should_emit_strided(done, draft_total, 4) {
            progress(
                &format!("Finalizing chapter {done} of {draft_total} & cross-references"),
                0.69 + 0.05 * (done as f32 / draft_total as f32),
            );
        }
        let Some(draft) = draft_opt else {
            continue;
        };
        finalize_draft_chapter(
            idx,
            draft,
            &mut builder,
            opf.cover_zip_path.as_deref(),
            cover_res_name.as_deref(),
            cover_template_eid,
            using_override_cover,
        );
    }

    if builder.sections.is_empty() {
        bail!("This EPUB contains no readable text or images.");
    }

    // Load verified embedded TTF/OTF publisher fonts referenced by @font-face
    if !builder.font_specs.is_empty() {
        let font_n = builder.font_specs.len();
        progress(
            &format!(
                "Loading {font_n} embedded publisher {}",
                if font_n == 1 { "font" } else { "fonts" }
            ),
            0.75,
        );
    }
    let embedded_fonts = load_embedded_fonts(&mut archive, &builder.font_specs);

    let section_count = builder.sections.len();
    progress(
        &format!(
            "Assembling reflowable KFX ({section_count} {})",
            if section_count == 1 {
                "section"
            } else {
                "sections"
            }
        ),
        0.77,
    );

    let sidecar_opts = SidecarOptions {
        generate_xray: overrides.generate_xray,
        generate_wordwise: overrides.generate_wordwise,
        wordwise_difficulty: overrides.wordwise_difficulty.clamp(1, 5),
    };
    let collect_pid_runs = sidecar_opts.generate_xray || sidecar_opts.generate_wordwise;

    // Assemble final CONT v2 KFX container and collect exact untruncated KFX PID text runs
    builder.spool.flush()?;
    let (mut container, max_pid, pid_runs) = build_reflowable_container(
        builder,
        &nav.toc_entries,
        &nav.page_list,
        &nav.landmarks,
        &nav.nav_loi,
        &nav.nav_lot,
        embedded_fonts,
        &opf.spine_files,
        &rich_meta,
        opf.effective_title_sort.as_deref(),
        opf.effective_author_sort.as_deref(),
        cover_res_name.as_deref(),
        cover_template_eid,
        title,
        author,
        &opf.language,
        opf.rtl,
        identity,
        asin,
        collect_pid_runs,
    );

    // Run Kindle USB sidecar generation (X-Ray .asc, Word Wise .kll, lockscreen cover thumbnail)
    // IN PARALLEL with streaming the finished KFX container to disk — they share zero mutable state!
    progress("Streaming KFX & generating sidecars", 0.80);
    let container_id = container.container_id.clone();
    let progress_mtx = std::sync::Mutex::new(&mut progress);
    let (sidecars, write_res) = std::thread::scope(|s| {
        let sidecar_handle = s.spawn(|| {
            generate_sidecar_bundle_from_pid_runs_with_progress(
                "book",
                &eff_asin,
                &container_id,
                eff_cde,
                cover_raw_bytes.as_deref(),
                &pid_runs,
                max_pid,
                sidecar_opts,
                |_done, _total| {},
            )
        });
        let write_res = container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label = format_bytes_progress("Streaming KFX file to disk", written, total);
            if let Ok(mut cb) = progress_mtx.lock() {
                cb(&label, 0.80 + 0.19 * frac);
            }
        });
        let sidecars = sidecar_handle.join().unwrap_or_default();
        (sidecars, write_res)
    });
    let (expected_len, payload_sha1) = write_res?;
    drop(pid_runs);
    drop(container);
    drop(spool);
    progress("Reflowable KFX ready", 1.0);
    Ok((
        ValidationSummary {
            content_hash: payload_sha1,
            bytes: expected_len,
            pages: 0,
        },
        sidecars,
    ))
}
