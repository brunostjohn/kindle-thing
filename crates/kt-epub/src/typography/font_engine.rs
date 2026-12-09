use super::{font_glyphs_lower::glyph_8x12_lower, font_glyphs_upper::glyph_8x12_upper};
use image::{Rgb, RgbImage};

// ============================================================================
// Crisp Analytically Anti-Aliased 8×12 Proportional & Monospace Font Engine
// ============================================================================

pub(super) struct TextDrawSpec<'a> {
    pub(super) text: &'a str,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) scale: f32,
    pub(super) bold: bool,
    pub(super) mono: bool,
    pub(super) tracking_px: f32,
    pub(super) color: Rgb<u8>,
}

pub(super) fn glyph_advance_px(
    ch: char,
    scale: f32,
    bold: bool,
    mono: bool,
    tracking_px: f32,
) -> f32 {
    if mono {
        return 6.4 * scale + tracking_px;
    }
    if ch == ' ' {
        return 3.4 * scale + tracking_px;
    }
    let (w, _) = glyph_8x12(ch);
    let pad = if bold { 1.85 } else { 1.15 };
    (w as f32 + pad) * scale + tracking_px
}

pub(super) fn measure_text_width(
    text: &str,
    scale: f32,
    bold: bool,
    mono: bool,
    tracking_px: f32,
) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for ch in text.chars() {
        total += glyph_advance_px(ch, scale, bold, mono, tracking_px);
        count += 1;
    }
    if count > 0 {
        // Trim trailing inter-character tracking on the final glyph
        total = (total - tracking_px).max(0.0);
    }
    total
}

pub(super) fn draw_text_aa(img: &mut RgbImage, spec: &TextDrawSpec<'_>) {
    let mut cursor_x = spec.x;
    for ch in spec.text.chars() {
        if ch != ' ' {
            let (gw, rows) = glyph_8x12(ch);
            let draw_x = if spec.mono {
                let offset = ((6.0 - gw as f32) * 0.5).max(0.0) * spec.scale;
                cursor_x + offset
            } else {
                cursor_x
            };
            draw_glyph_aa(
                img, draw_x, spec.y, spec.scale, spec.bold, &rows, spec.color,
            );
        }
        cursor_x += glyph_advance_px(ch, spec.scale, spec.bold, spec.mono, spec.tracking_px);
    }
}

fn draw_glyph_aa(
    img: &mut RgbImage,
    x: f32,
    y: f32,
    scale: f32,
    bold: bool,
    rows: &[u8; 12],
    color: Rgb<u8>,
) {
    if scale <= 0.1 {
        return;
    }
    let img_w = img.width() as i32;
    let img_h = img.height() as i32;
    let px0 = (x.floor() as i32).max(0);
    let py0 = (y.floor() as i32).max(0);
    let px1 = ((x + 8.0 * scale).ceil() as i32).min(img_w);
    let py1 = ((y + 12.0 * scale).ceil() as i32).min(img_h);
    if px0 >= px1 || py0 >= py1 {
        return;
    }

    let mut effective_rows = *rows;
    if bold {
        for r in &mut effective_rows {
            *r |= *r >> 1;
        }
    }

    let inv_scale = 1.0 / scale;
    let norm = scale * scale;
    let stride = (img_w as usize) * 3;
    let raw: &mut [u8] = img.as_mut();
    let [fg_r, fg_g, fg_b] = color.0;
    let fg_rf = fg_r as f32;
    let fg_gf = fg_g as f32;
    let fg_bf = fg_b as f32;

    for py in py0..py1 {
        let sy0 = (py as f32 - y) * inv_scale;
        let sy1 = sy0 + inv_scale;
        let iy0 = (sy0.floor() as i32).max(0);
        let iy1 = ((sy1.ceil() as i32) - 1).min(11);
        if iy0 > iy1 {
            continue;
        }

        // Precompute non-empty glyph rows and their vertical overlap weights once per scanline.
        let mut active_rows = [(0u8, 0.0f32); 12];
        let mut active_len = 0usize;
        for iy in iy0..=iy1 {
            let row_bits = effective_rows[iy as usize];
            if row_bits == 0 {
                continue;
            }
            let oy = (sy1.min((iy + 1) as f32) - sy0.max(iy as f32)).max(0.0);
            if oy > 0.0 {
                active_rows[active_len] = (row_bits, oy);
                active_len += 1;
            }
        }
        if active_len == 0 {
            continue;
        }

        let dst_row = &mut raw[(py as usize) * stride..((py as usize) + 1) * stride];
        for px in px0..px1 {
            let sx0 = (px as f32 - x) * inv_scale;
            let sx1 = sx0 + inv_scale;
            let ix0 = (sx0.floor() as i32).max(0);
            let ix1 = ((sx1.ceil() as i32) - 1).min(7);
            if ix0 > ix1 {
                continue;
            }

            let mut area = 0.0f32;
            for &(row_bits, oy) in &active_rows[..active_len] {
                for ix in ix0..=ix1 {
                    if (row_bits >> (7 - ix)) & 1 != 0 {
                        let ox = (sx1.min((ix + 1) as f32) - sx0.max(ix as f32)).max(0.0);
                        area += ox * oy;
                    }
                }
            }

            let alpha = (area * norm).clamp(0.0, 1.0);
            if alpha <= 0.004 {
                continue;
            }
            let off = (px as usize) * 3;
            if alpha >= 0.996 {
                dst_row[off] = fg_r;
                dst_row[off + 1] = fg_g;
                dst_row[off + 2] = fg_b;
            } else {
                let inv = 1.0 - alpha;
                dst_row[off] = (fg_rf * alpha + dst_row[off] as f32 * inv).round() as u8;
                dst_row[off + 1] = (fg_gf * alpha + dst_row[off + 1] as f32 * inv).round() as u8;
                dst_row[off + 2] = (fg_bf * alpha + dst_row[off + 2] as f32 * inv).round() as u8;
            }
        }
    }
}

/// Complete 8×12 printable ASCII + typographic punctuation glyph table.
/// Returns `(ink_width_cols, rows)` where bit 7 (`0x80`) is column 0, baseline is row 8,
/// cap height is rows `1..=8`, x-height is rows `3..=8`, and descenders sit on rows `9..=10`.
fn glyph_8x12(ch: char) -> (u8, [u8; 12]) {
    glyph_8x12_upper(ch).unwrap_or_else(|| glyph_8x12_lower(ch))
}
