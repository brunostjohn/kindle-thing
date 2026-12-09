use super::types::{BookPreviewBlock, BookPreviewRequest, COVER_PREVIEW_MAX_EDGE};
use anyhow::{Context, Result, bail};
use image::{ImageReader, RgbImage};
use kt_core::text::collapse_whitespace;
use kt_epub::typography::{
    CustomCssOverrides, ReadingPreset, TypographyConfig, parse_custom_css_overrides,
};
use kt_media::{
    covers::{generate_typographic_cover_jpeg, load_custom_cover_jpeg},
    filters::resize_rgb_fast,
    images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb},
};
use kt_metadata::format_series_badge;
use pic_scale::ResamplingFunction;
use std::{io::Cursor, path::Path};

pub(super) fn resolve_cover_raster<F>(
    custom_cover: Option<&Path>,
    read_embedded: F,
    req: &BookPreviewRequest,
    effective_title: &str,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32, String, bool)>
where
    F: FnOnce() -> Option<Vec<u8>>,
{
    if let Some(path) = custom_cover
        && let Ok(bytes) = load_custom_cover_jpeg(path)
    {
        let (jpeg, w, h) = process_raster_bytes(&bytes, COVER_PREVIEW_MAX_EDGE, monochrome)?;
        return Ok((jpeg, w, h, "Custom Cover".to_owned(), false));
    }
    if let Some(embedded) = read_embedded()
        && let Ok((jpeg, w, h)) =
            process_raster_bytes(&embedded, COVER_PREVIEW_MAX_EDGE, monochrome)
    {
        return Ok((jpeg, w, h, "Book Cover".to_owned(), false));
    }
    let series_badge = format_series_badge(&req.series, &req.series_index);
    let generated =
        generate_typographic_cover_jpeg(effective_title, &req.author, series_badge.as_deref())?;
    let (jpeg, w, h) = process_raster_bytes(&generated, COVER_PREVIEW_MAX_EDGE, monochrome)?;
    Ok((jpeg, w, h, "Auto-Generated Cover".to_owned(), true))
}

pub(super) fn resolve_display_title(override_title: &str, fallback_title: &str) -> String {
    let trimmed = override_title.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if !fallback_title.trim().is_empty() {
        fallback_title.trim().to_owned()
    } else {
        "Untitled Book".to_owned()
    }
}

pub(super) fn pick_default_reading_section(
    spine_titles: &[String],
    cover_offset: usize,
    total_sections: usize,
) -> usize {
    if spine_titles.is_empty() {
        return 0;
    }
    // Skip obvious cover-wrapper XHTML pages when opening at the initial reading page
    for (idx, title) in spine_titles.iter().enumerate() {
        let lower = title.to_ascii_lowercase();
        let is_frontmatter_wrapper = lower == "cover"
            || lower == "cover page"
            || lower == "titlepage"
            || lower == "title page";
        if !is_frontmatter_wrapper {
            return (idx + cover_offset).min(total_sections - 1);
        }
    }
    cover_offset.min(total_sections - 1)
}

pub(super) fn compute_effective_css(
    publisher_css: &CustomCssOverrides,
    typography: &TypographyConfig,
    apply_processing: bool,
) -> CustomCssOverrides {
    if !apply_processing {
        return publisher_css.clone();
    }
    let user_css = parse_custom_css_overrides(&typography.custom_css);
    publisher_css.merged_with(&user_css)
}

pub(super) fn build_processing_badges(
    req: &BookPreviewRequest,
    is_pdf_replica: bool,
    is_pdf_reflow: bool,
    is_fixed_layout: bool,
    has_custom_cover: bool,
    is_generated_cover: bool,
) -> Vec<String> {
    if !req.apply_processing {
        return vec!["Original (unprocessed)".to_owned()];
    }
    let mut badges = Vec::new();
    if is_pdf_replica {
        badges.push("Print Replica PDF".to_owned());
    } else if is_pdf_reflow {
        badges.push("PDF Reflow".to_owned());
    } else if is_fixed_layout {
        badges.push("Fixed Layout".to_owned());
    }

    if !is_pdf_replica && !is_fixed_layout {
        let t = &req.typography;
        if t.preset != ReadingPreset::Publisher {
            badges.push(format!("{} preset", t.preset.label()));
        } else if t.is_noop() {
            badges.push("Publisher typography".to_owned());
        }
        if t.drop_caps {
            badges.push("Drop caps".to_owned());
        }
        if !t.custom_css.trim().is_empty() {
            badges.push("Custom CSS".to_owned());
        }
    }

    if has_custom_cover {
        badges.push("Custom cover".to_owned());
    } else if is_generated_cover {
        badges.push("Auto-generated cover".to_owned());
    }

    if req.kindle_model.is_color() {
        badges.push("Color E-Ink".to_owned());
    } else {
        badges.push("Monochrome E-Ink".to_owned());
    }
    badges
}

pub(super) fn apply_chapter_lead_drop_cap(blocks: &mut [BookPreviewBlock], enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    for block in blocks.iter_mut() {
        if let BookPreviewBlock::Paragraph {
            spans,
            is_chapter_lead,
            ..
        } = block
        {
            let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
            let trimmed = plain.trim();
            if trimmed.chars().count() >= 24
                && trimmed.chars().next().is_some_and(char::is_alphabetic)
            {
                *is_chapter_lead = true;
                return true;
            }
        }
    }
    false
}

pub(super) fn decode_rgb_from_bytes(bytes: &[u8]) -> Result<RgbImage> {
    let img = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("Couldn't detect image format.")?
        .decode()
        .context("Couldn't decode image.")?;
    Ok(into_flatten_to_rgb(img))
}

pub(super) fn process_raster_bytes(
    bytes: &[u8],
    max_edge: u32,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let rgb = decode_rgb_from_bytes(bytes)?;
    process_rgb_image(rgb, max_edge, monochrome)
}

pub(super) fn process_rgb_image(
    mut rgb: RgbImage,
    max_edge: u32,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let (w, h) = (rgb.width(), rgb.height());
    if w == 0 || h == 0 {
        bail!("Preview image has zero dimensions.");
    }
    if w > max_edge || h > max_edge {
        let scale = (f64::from(max_edge) / f64::from(w.max(h))).min(1.0);
        let nw = ((f64::from(w) * scale).round() as u32).max(1);
        let nh = ((f64::from(h) * scale).round() as u32).max(1);
        rgb = resize_rgb_fast(&rgb, nw, nh, ResamplingFunction::Lanczos3);
    }
    if monochrome {
        for px in rgb.pixels_mut() {
            let [r, g, b] = px.0;
            let luma = ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8;
            px.0 = [luma, luma, luma];
        }
    }
    let (out_w, out_h) = (rgb.width(), rgb.height());
    let jpeg = encode_opaque_jpeg_rgb(&rgb, 84)?;
    Ok((jpeg, out_w, out_h))
}

pub(super) fn detect_css_sans_serif(css: &str) -> bool {
    let lower = css.to_ascii_lowercase();
    for line in lower.lines() {
        let trimmed = line.trim();
        if trimmed.contains("font-family")
            && (trimmed.contains("sans-serif")
                || trimmed.contains("helvetica")
                || trimmed.contains("arial")
                || trimmed.contains("inter"))
            && !trimmed.contains("monospace")
        {
            return true;
        }
    }
    false
}

pub(super) fn format_stem_title(stem: &str) -> String {
    let cleaned = stem.replace(['_', '-'], " ");
    collapse_whitespace(&cleaned)
}
