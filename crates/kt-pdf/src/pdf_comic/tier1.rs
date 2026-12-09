use super::{
    MAX_CANVAS_DIM, MAX_DECODED_IMAGE_BYTES,
    tier1_decode::{apply_axis_orientation, apply_page_rotation, unpack_raw_samples_to_rgb},
    types::{DrawnImage, IndexedComicPage, PdfPageOutput},
};
use crate::pdf_lowlevel::{
    ImagePredictorHint, MAX_IMAGE_STREAM_BYTES, PdfFilterKind, StreamSource,
    decode_stream_with_filters, jpeg_sof_components, read_stream_bytes,
};
use image::{
    ImageFormat, Rgb, RgbImage,
    imageops::{self, FilterType},
};

pub(super) fn try_extract_page_tier1_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    if page.visible_text_chars > 0 || page.vector_paint_ops > 0 || page.has_inline_image {
        return None;
    }

    // Path A: Single full-page image (lossless JPEG passthrough or pure-Rust Flate/raw decode).
    if page.drawn_images.len() == 1 {
        let img = &page.drawn_images[0];
        if img.coverage >= 0.90 && img.is_pure_rust_decodable() {
            return extract_single_image_tier1_output(img, page.rotation, source);
        }
        return None;
    }

    // Path B: Multi-strip tiled raster page (2..=64 axis-aligned strips covering >= 85%).
    if (2..=64).contains(&page.drawn_images.len())
        && page.total_image_coverage >= 0.85
        && page
            .drawn_images
            .iter()
            .all(DrawnImage::is_pure_rust_decodable)
    {
        return stitch_multi_strip_page_tier1_output(page, source).map(PdfPageOutput::Rgb);
    }

    None
}

pub(super) fn try_extract_largest_image_best_effort_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    let best = page
        .drawn_images
        .iter()
        .filter(|img| img.is_pure_rust_decodable())
        .max_by(|a, b| a.coverage.total_cmp(&b.coverage))?;
    extract_single_image_tier1_output(best, page.rotation, source)
}

fn extract_single_image_tier1_output(
    img: &DrawnImage,
    page_rotation: i32,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    let orient = img.axis_orient?;
    let range = img.stream_range?;
    let page_rot = page_rotation.rem_euclid(360);

    // Lossless /DCTDecode JPEG fast path
    if let Some(last) = img.filters.last()
        && last.kind == PdfFilterKind::DctDecode
    {
        let outer = &img.filters[..img.filters.len() - 1];
        let jpeg_bytes = if outer.is_empty() {
            read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES).ok()?
        } else {
            decode_stream_with_filters(source, range, outer, None, MAX_IMAGE_STREAM_BYTES).ok()?
        };
        if !jpeg_bytes.starts_with(&[0xFF, 0xD8]) {
            return None;
        }
        let comps = jpeg_sof_components(&jpeg_bytes)?;
        if !matches!(comps, 1 | 3) {
            // CMYK/YCCK JPEG must fall through to Tier 2.
            return None;
        }
        if orient.is_identity() && page_rot == 0 {
            return Some(PdfPageOutput::RawJpeg(jpeg_bytes));
        }
        let decoded = image::load_from_memory_with_format(&jpeg_bytes, ImageFormat::Jpeg)
            .ok()?
            .to_rgb8();
        let oriented = apply_page_rotation(apply_axis_orientation(decoded, orient), page_rot);
        return Some(PdfPageOutput::Rgb(oriented));
    }

    // Pure-Rust decoded raster image (Flate + PNG/TIFF predictor, raw, RGB/Gray/CMYK/Indexed)
    let rgb = decode_drawn_image_to_rgb(img, source)?;
    let oriented = apply_page_rotation(apply_axis_orientation(rgb, orient), page_rot);
    Some(PdfPageOutput::Rgb(oriented))
}

fn stitch_multi_strip_page_tier1_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<RgbImage> {
    let pw = page.page_box.width();
    let ph = page.page_box.height();
    if pw <= 1.0 || ph <= 1.0 {
        return None;
    }

    // Estimate native page resolution (pixels per point) from strips.
    let mut px_per_pt = 0.0_f64;
    for img in &page.drawn_images {
        let orient = img.axis_orient?;
        let sw_pt = img.unclipped_rect.width();
        let sh_pt = img.unclipped_rect.height();
        if sw_pt > 1.0 && sh_pt > 1.0 {
            let (eff_w, eff_h) = if orient.swaps_axes() {
                (img.height as f64, img.width as f64)
            } else {
                (img.width as f64, img.height as f64)
            };
            px_per_pt = px_per_pt.max(eff_w / sw_pt).max(eff_h / sh_pt);
        }
    }
    if px_per_pt <= 0.0 || !px_per_pt.is_finite() {
        return None;
    }

    let raw_w = (pw * px_per_pt).round();
    let raw_h = (ph * px_per_pt).round();
    let clamp_scale = (MAX_CANVAS_DIM as f64 / raw_w.max(1.0))
        .min(MAX_CANVAS_DIM as f64 / raw_h.max(1.0))
        .min(1.0);
    let canvas_w = ((raw_w * clamp_scale).round() as u32).clamp(1, MAX_CANVAS_DIM);
    let canvas_h = ((raw_h * clamp_scale).round() as u32).clamp(1, MAX_CANVAS_DIM);

    let mut canvas = RgbImage::from_pixel(canvas_w, canvas_h, Rgb([255, 255, 255]));
    for img in &page.drawn_images {
        let orient = img.axis_orient?;
        let strip_rgb = apply_axis_orientation(decode_drawn_image_to_rgb(img, source)?, orient);
        let r = img.unclipped_rect;
        let dst_x0 = ((r.x0 - page.page_box.x0) / pw * canvas_w as f64).round() as i64;
        let dst_x1 = ((r.x1 - page.page_box.x0) / pw * canvas_w as f64).round() as i64;
        let dst_y0 = ((page.page_box.y1 - r.y1) / ph * canvas_h as f64).round() as i64;
        let dst_y1 = ((page.page_box.y1 - r.y0) / ph * canvas_h as f64).round() as i64;
        let dst_w = (dst_x1 - dst_x0).max(0) as u32;
        let dst_h = (dst_y1 - dst_y0).max(0) as u32;
        if dst_w == 0 || dst_h == 0 || dst_w > MAX_CANVAS_DIM * 2 || dst_h > MAX_CANVAS_DIM * 2 {
            continue;
        }
        let placed = if strip_rgb.width() == dst_w && strip_rgb.height() == dst_h {
            strip_rgb
        } else {
            imageops::resize(&strip_rgb, dst_w, dst_h, FilterType::CatmullRom)
        };
        blit_rgb_clamped(&mut canvas, &placed, dst_x0, dst_y0);
    }

    Some(apply_page_rotation(canvas, page.rotation))
}

fn blit_rgb_clamped(dst: &mut RgbImage, src: &RgbImage, dst_x0: i64, dst_y0: i64) {
    let dw = dst.width() as i64;
    let dh = dst.height() as i64;
    let sw = src.width() as i64;
    let sh = src.height() as i64;

    let x_start = dst_x0.max(0);
    let y_start = dst_y0.max(0);
    let x_end = (dst_x0 + sw).min(dw);
    let y_end = (dst_y0 + sh).min(dh);
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    let copy_cols = (x_end - x_start) as usize;
    let src_x0 = (x_start - dst_x0) as usize;
    let dst_row_stride = (dst.width() as usize) * 3;
    let src_row_stride = (src.width() as usize) * 3;
    let dst_raw: &mut [u8] = dst.as_mut();
    let src_raw = src.as_raw();

    for y in y_start..y_end {
        let dy = y as usize;
        let sy = (y - dst_y0) as usize;
        let d_off = dy * dst_row_stride + (x_start as usize) * 3;
        let s_off = sy * src_row_stride + src_x0 * 3;
        let bytes = copy_cols * 3;
        dst_raw[d_off..d_off + bytes].copy_from_slice(&src_raw[s_off..s_off + bytes]);
    }
}

fn decode_drawn_image_to_rgb(img: &DrawnImage, source: &mut StreamSource<'_>) -> Option<RgbImage> {
    let range = img.stream_range?;
    if let Some(last) = img.filters.last()
        && last.kind == PdfFilterKind::DctDecode
    {
        let outer = &img.filters[..img.filters.len() - 1];
        let jpeg_bytes = if outer.is_empty() {
            read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES).ok()?
        } else {
            decode_stream_with_filters(source, range, outer, None, MAX_IMAGE_STREAM_BYTES).ok()?
        };
        if !jpeg_bytes.starts_with(&[0xFF, 0xD8]) {
            return None;
        }
        let comps = jpeg_sof_components(&jpeg_bytes)?;
        if !matches!(comps, 1 | 3) {
            return None;
        }
        return image::load_from_memory_with_format(&jpeg_bytes, ImageFormat::Jpeg)
            .ok()
            .map(|d| d.to_rgb8());
    }

    let hint = ImagePredictorHint {
        width: img.width as usize,
        height: img.height as usize,
        colors: img.color_space.components().max(1),
        bpc: usize::from(img.bpc),
    };
    let decoded = decode_stream_with_filters(
        source,
        range,
        &img.filters,
        Some(hint),
        MAX_DECODED_IMAGE_BYTES,
    )
    .ok()?;
    unpack_raw_samples_to_rgb(
        decoded,
        img.width,
        img.height,
        img.bpc,
        &img.color_space,
        source,
    )
}
