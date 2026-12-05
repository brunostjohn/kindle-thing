use crate::{
    engine::{
        archives::{
            ComicArchiveKind, detect_comic_archive_kind, inspect_cbr_or_cb7,
            list_cbt_image_entries, read_cbr_or_cb7_sample_page, read_cbt_entry,
        },
        filters::{crop_page_margins, erase_rainbow_rgb},
        images::{
            cbz_image_entries, encode_opaque_jpeg_rgb, image_paths, into_flatten_to_rgb,
            read_cbz_entry,
        },
        panels::{PanelRect, detect_panels_from_image},
    },
    settings::ComicPanelMode,
};
use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageReader, Rgb, RgbImage, imageops::FilterType};
use std::{fs, io::Cursor, path::Path};

#[derive(Clone, Debug)]
pub struct ComicPreviewRequest {
    pub page_index: usize,
    pub rtl: bool,
    pub panel_mode: ComicPanelMode,
    pub crop_margins: bool,
    pub rainbow_eraser: bool,
    pub auto_contrast: bool,
    pub apply_filters: bool,
    pub show_panel_boxes: bool,
}

#[derive(Clone, Debug)]
pub struct ComicPreviewOutput {
    pub page_index: usize,
    pub total_pages: usize,
    #[cfg(test)]
    pub panel_count: usize,
    pub preview_jpeg: Vec<u8>,
}

/// Render an in-app live preview of a single comic page with optional margin crop,
/// rainbow eraser, auto-contrast stretch, and numbered Guided View / Virtual Panel overlay boxes!
pub fn render_comic_page_preview(
    source: &Path,
    req: &ComicPreviewRequest,
) -> Result<ComicPreviewOutput> {
    let (raw_bytes, total_pages, clamped_idx) = load_comic_page_bytes(source, req.page_index)?;
    let reader = ImageReader::new(Cursor::new(&raw_bytes))
        .with_guessed_format()
        .context("Couldn't detect comic page image format.")?;
    let decoded = reader.decode().context("Couldn't decode comic page.")?;

    let mut rgb = into_flatten_to_rgb(decoded);
    if req.apply_filters {
        if req.crop_margins {
            let (out, _) = crop_page_margins(rgb);
            rgb = out;
        }
        if req.rainbow_eraser {
            erase_rainbow_rgb(&mut rgb);
        }
        if req.auto_contrast {
            apply_preview_auto_contrast(&mut rgb);
        }
    }

    let orig_w = rgb.width().max(1);
    let orig_h = rgb.height().max(1);

    // Detect panels using the exact same production algorithm as KFX output without cloning `rgb`.
    let panels: Vec<PanelRect> = if req.panel_mode != ComicPanelMode::Off {
        match req.panel_mode {
            ComicPanelMode::GuidedView => {
                let dyn_img = DynamicImage::ImageRgb8(rgb);
                let analysis = detect_panels_from_image(&dyn_img, req.rtl);
                let DynamicImage::ImageRgb8(back) = dyn_img else {
                    unreachable!()
                };
                rgb = back;
                if analysis.panels.is_empty() {
                    virtual_quadrants(orig_w, orig_h, req.rtl)
                } else {
                    analysis.panels.into_iter().map(|p| p.rect).collect()
                }
            }
            ComicPanelMode::VirtualPanels => virtual_quadrants(orig_w, orig_h, req.rtl),
            ComicPanelMode::Off => Vec::new(),
        }
    } else {
        Vec::new()
    };

    // Scale down to a snappy UI preview size (max 720px on longest edge) before drawing crisp boxes
    let max_edge = 720u32;
    let (pw, ph) = if orig_w.max(orig_h) > max_edge {
        let scale = max_edge as f64 / orig_w.max(orig_h) as f64;
        (
            ((orig_w as f64 * scale).round() as u32).max(1),
            ((orig_h as f64 * scale).round() as u32).max(1),
        )
    } else {
        (orig_w, orig_h)
    };
    let mut canvas = if (pw, ph) != (orig_w, orig_h) {
        image::imageops::resize(&rgb, pw, ph, FilterType::Triangle)
    } else {
        rgb
    };

    if req.show_panel_boxes && !panels.is_empty() {
        let sx = pw as f64 / orig_w as f64;
        let sy = ph as f64 / orig_h as f64;
        const PALETTE: [Rgb<u8>; 6] = [
            Rgb([37, 99, 235]),  // royal blue
            Rgb([16, 185, 129]), // emerald
            Rgb([245, 158, 11]), // amber
            Rgb([236, 72, 153]), // pink
            Rgb([139, 92, 246]), // violet
            Rgb([14, 165, 233]), // sky
        ];
        for (idx, rect) in panels.iter().enumerate() {
            let x0 = ((rect.x as f64 * sx).round() as u32).min(pw.saturating_sub(1));
            let y0 = ((rect.y as f64 * sy).round() as u32).min(ph.saturating_sub(1));
            let rw = ((rect.width as f64 * sx).round() as u32).max(2);
            let rh = ((rect.height as f64 * sy).round() as u32).max(2);
            let x1 = (x0 + rw).min(pw).saturating_sub(1);
            let y1 = (y0 + rh).min(ph).saturating_sub(1);
            let color = PALETTE[idx % PALETTE.len()];
            draw_box_outline(&mut canvas, x0, y0, x1, y1, 3, color);
            draw_number_badge(&mut canvas, x0 + 5, y0 + 5, idx + 1, color);
        }
    }

    let preview_jpeg = encode_opaque_jpeg_rgb(&canvas, 86)?;
    Ok(ComicPreviewOutput {
        page_index: clamped_idx,
        total_pages,
        #[cfg(test)]
        panel_count: panels.len(),
        preview_jpeg,
    })
}

fn load_comic_page_bytes(source: &Path, page_index: usize) -> Result<(Vec<u8>, usize, usize)> {
    match detect_comic_archive_kind(source) {
        Some(ComicArchiveKind::Cbz) => {
            let entries = cbz_image_entries(source)?;
            let idx = page_index.min(entries.len().saturating_sub(1));
            let bytes = read_cbz_entry(source, &entries[idx])?;
            Ok((bytes, entries.len(), idx))
        }
        Some(ComicArchiveKind::Cbt) => {
            let entries = list_cbt_image_entries(source)?;
            let idx = page_index.min(entries.len().saturating_sub(1));
            let bytes = read_cbt_entry(source, &entries[idx])?;
            Ok((bytes, entries.len(), idx))
        }
        Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
            let inspected = inspect_cbr_or_cb7(source)?;
            let total = inspected.entries.len();
            let idx = page_index.min(total.saturating_sub(1));
            if idx == 0
                && let Some(bytes) = inspected.first_image_bytes
            {
                return Ok((bytes, total, 0));
            }
            let bytes = read_cbr_or_cb7_sample_page(source, &inspected.entries[idx])
                .ok_or_else(|| anyhow::anyhow!("Couldn't read preview page from archive."))?;
            Ok((bytes, total, idx))
        }
        None => {
            let paths = image_paths(source)?;
            if paths.is_empty() {
                bail!("No comic images found in that folder.");
            }
            let idx = page_index.min(paths.len().saturating_sub(1));
            let bytes = fs::read(&paths[idx])?;
            Ok((bytes, paths.len(), idx))
        }
    }
}

fn virtual_quadrants(w: u32, h: u32, rtl: bool) -> Vec<PanelRect> {
    let hw = (w / 2).max(1);
    let hh = (h / 2).max(1);
    let rw = w.saturating_sub(hw).max(1);
    let bh = h.saturating_sub(hh).max(1);
    if rtl {
        vec![
            PanelRect {
                x: hw,
                y: 0,
                width: rw,
                height: hh,
            },
            PanelRect {
                x: 0,
                y: 0,
                width: hw,
                height: hh,
            },
            PanelRect {
                x: hw,
                y: hh,
                width: rw,
                height: bh,
            },
            PanelRect {
                x: 0,
                y: hh,
                width: hw,
                height: bh,
            },
        ]
    } else {
        vec![
            PanelRect {
                x: 0,
                y: 0,
                width: hw,
                height: hh,
            },
            PanelRect {
                x: hw,
                y: 0,
                width: rw,
                height: hh,
            },
            PanelRect {
                x: 0,
                y: hh,
                width: hw,
                height: bh,
            },
            PanelRect {
                x: hw,
                y: hh,
                width: rw,
                height: bh,
            },
        ]
    }
}

fn apply_preview_auto_contrast(rgb: &mut RgbImage) {
    let mut hist = [0u64; 256];
    for px in rgb.pixels() {
        let luma = ((px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8) as usize;
        hist[luma] += 1;
    }
    let total = (rgb.width() as u64) * (rgb.height() as u64);
    if total == 0 {
        return;
    }
    let lo_target = total / 50; // 2%
    let hi_target = total - total / 50; // 98%
    let mut acc = 0u64;
    let mut lo = 0u8;
    let mut hi = 255u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= lo_target {
            lo = v as u8;
            break;
        }
    }
    acc = 0;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= hi_target {
            hi = v as u8;
            break;
        }
    }
    if hi <= lo.saturating_add(16) {
        return;
    }
    let span = (hi - lo) as f32;
    for px in rgb.pixels_mut() {
        for ch in &mut px.0 {
            let scaled = ((*ch as f32 - lo as f32) / span * 255.0).clamp(0.0, 255.0);
            *ch = scaled.round() as u8;
        }
    }
}

fn draw_box_outline(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    thick: u32,
    color: Rgb<u8>,
) {
    let (w, h) = img.dimensions();
    let blend = |img: &mut RgbImage, x: u32, y: u32, c: Rgb<u8>| {
        if x < w && y < h {
            let dst = img.get_pixel_mut(x, y);
            dst.0[0] = ((dst.0[0] as u16 + c.0[0] as u16 * 3) / 4) as u8;
            dst.0[1] = ((dst.0[1] as u16 + c.0[1] as u16 * 3) / 4) as u8;
            dst.0[2] = ((dst.0[2] as u16 + c.0[2] as u16 * 3) / 4) as u8;
        }
    };
    for t in 0..thick {
        for x in x0..=x1 {
            blend(img, x, y0.saturating_add(t), color);
            blend(img, x, y1.saturating_sub(t), color);
        }
        for y in y0..=y1 {
            blend(img, x0.saturating_add(t), y, color);
            blend(img, x1.saturating_sub(t), y, color);
        }
    }
}

fn draw_number_badge(img: &mut RgbImage, bx: u32, by: u32, num: usize, bg: Rgb<u8>) {
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], // 0
        [0b010, 0b110, 0b010, 0b010, 0b111], // 1
        [0b111, 0b001, 0b111, 0b100, 0b111], // 2
        [0b111, 0b001, 0b111, 0b001, 0b111], // 3
        [0b101, 0b101, 0b111, 0b001, 0b001], // 4
        [0b111, 0b100, 0b111, 0b001, 0b111], // 5
        [0b111, 0b100, 0b111, 0b101, 0b111], // 6
        [0b111, 0b001, 0b010, 0b010, 0b010], // 7
        [0b111, 0b101, 0b111, 0b101, 0b111], // 8
        [0b111, 0b101, 0b111, 0b001, 0b111], // 9
    ];
    let text = num.to_string();
    let scale = 2u32;
    let char_w = 4 * scale;
    let pad = 4u32;
    let bw = text.len() as u32 * char_w + pad * 2;
    let bh = 5 * scale + pad * 2;
    let (w, h) = img.dimensions();
    for dy in 0..bh {
        for dx in 0..bw {
            if bx + dx < w && by + dy < h {
                img.put_pixel(bx + dx, by + dy, bg);
            }
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let Some(d) = ch.to_digit(10) else {
            continue;
        };
        let glyph = DIGITS[d as usize];
        let gx = bx + pad + ci as u32 * char_w;
        let gy = by + pad;
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col in 0..3u32 {
                if (bits >> (2 - col)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + col * scale + sx;
                            let py = gy + row_idx as u32 * scale + sy;
                            if px < w && py < h {
                                img.put_pixel(px, py, Rgb([255, 255, 255]));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn renders_guided_view_panel_overlay_preview_jpeg() {
        let dir = std::env::temp_dir().join(format!("kt-preview-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // Draw a crisp 4-panel comic page on white canvas
        let mut page = RgbImage::from_pixel(800, 1200, Rgb([255, 255, 255]));
        for (px, py, pw, ph, col) in [
            (40u32, 40u32, 340u32, 540u32, Rgb([120, 120, 120])),
            (420, 40, 340, 540, Rgb([90, 90, 90])),
            (40, 620, 340, 540, Rgb([100, 100, 100])),
            (420, 620, 340, 540, Rgb([80, 80, 80])),
        ] {
            for y in py..py + ph {
                for x in px..px + pw {
                    let border = x < px + 5 || x >= px + pw - 5 || y < py + 5 || y >= py + ph - 5;
                    page.put_pixel(x, y, if border { Rgb([10, 10, 10]) } else { col });
                }
            }
        }
        let jpg = encode_opaque_jpeg_rgb(&page, 90).unwrap();
        fs::write(dir.join("001.jpg"), &jpg).unwrap();

        let out = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                page_index: 0,
                rtl: true,
                panel_mode: ComicPanelMode::GuidedView,
                crop_margins: false,
                rainbow_eraser: false,
                auto_contrast: true,
                apply_filters: true,
                show_panel_boxes: true,
            },
        )
        .unwrap();
        assert_eq!(out.total_pages, 1);
        assert_eq!(out.panel_count, 4);
        assert!(out.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

        let _ = fs::remove_dir_all(dir);
    }
}
