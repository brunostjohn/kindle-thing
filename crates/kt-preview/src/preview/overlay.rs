use image::{Rgb, RgbImage};
use kt_media::panels::PanelRect;

pub(super) fn virtual_quadrants(w: u32, h: u32, rtl: bool) -> Vec<PanelRect> {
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

pub(super) fn apply_preview_auto_contrast(rgb: &mut RgbImage) {
    let mut hist = [0u64; 256];
    let raw: &mut [u8] = rgb.as_mut();
    for &[r, g, b] in raw.as_chunks::<3>().0 {
        let luma = ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as usize;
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
    let mut lut = [0u8; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let scaled = ((v as f32 - lo as f32) / span * 255.0).clamp(0.0, 255.0);
        *slot = scaled.round() as u8;
    }
    let raw: &mut [u8] = rgb.as_mut();
    for ch in raw {
        *ch = lut[*ch as usize];
    }
}

pub(super) fn draw_panel_overlays(
    canvas: &mut RgbImage,
    orig_w: u32,
    orig_h: u32,
    panels: &[PanelRect],
) {
    let (pw, ph) = canvas.dimensions();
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
        draw_box_outline(canvas, x0, y0, x1, y1, 3, color);
        draw_number_badge(canvas, x0 + 5, y0 + 5, idx + 1, color);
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
