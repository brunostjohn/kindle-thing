mod basic;
mod hostile;

use image::{Rgb, RgbImage};

pub(super) fn draw_panel(
    img: &mut RgbImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    border: Rgb<u8>,
    fill: Rgb<u8>,
) {
    for py in y..(y + h).min(img.height()) {
        for px in x..(x + w).min(img.width()) {
            let on_edge = px < x + 4 || px + 4 >= x + w || py < y + 4 || py + 4 >= y + h;
            img.put_pixel(px, py, if on_edge { border } else { fill });
        }
    }
}

pub(super) fn fill_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, c: Rgb<u8>) {
    let iw = img.width() as i32;
    let ih = img.height() as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(iw);
    let y1 = (y + h).min(ih);
    for py in y0..y1 {
        for px in x0..x1 {
            img.put_pixel(px as u32, py as u32, c);
        }
    }
}

pub(super) fn stroke_rect(
    img: &mut RgbImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    thick: i32,
    c: Rgb<u8>,
) {
    fill_rect(img, x, y, w, thick, c);
    fill_rect(img, x, y + h - thick, w, thick, c);
    fill_rect(img, x, y, thick, h, c);
    fill_rect(img, x + w - thick, y, thick, h, c);
}

pub(super) fn draw_ellipse(
    img: &mut RgbImage,
    cx: i32,
    cy: i32,
    rx: i32,
    ry: i32,
    fill: Option<Rgb<u8>>,
    stroke: Option<(i32, Rgb<u8>)>,
) {
    let iw = img.width() as i32;
    let ih = img.height() as i32;
    let x0 = (cx - rx - 6).max(0);
    let x1 = (cx + rx + 6).min(iw);
    let y0 = (cy - ry - 6).max(0);
    let y1 = (cy + ry + 6).min(ih);
    for py in y0..y1 {
        for px in x0..x1 {
            let dx = (px - cx) as f64 / rx.max(1) as f64;
            let dy = (py - cy) as f64 / ry.max(1) as f64;
            let d = (dx * dx + dy * dy).sqrt();
            if d <= 1.0
                && let Some(fc) = fill
            {
                img.put_pixel(px as u32, py as u32, fc);
            }
            if let Some((th, sc)) = stroke {
                let inner = 1.0 - (th as f64 / rx.min(ry).max(1) as f64);
                if d <= 1.0 && d >= inner {
                    img.put_pixel(px as u32, py as u32, sc);
                }
            }
        }
    }
}

pub(super) fn draw_text_bars(
    img: &mut RgbImage,
    cx: i32,
    cy: i32,
    lines: i32,
    line_w: i32,
    c: Rgb<u8>,
) {
    let start_y = cy - (lines * 14) / 2;
    for i in 0..lines {
        let lw = if i == lines - 1 {
            line_w * 3 / 4
        } else {
            line_w
        };
        fill_rect(img, cx - lw / 2, start_y + i * 16, lw, 6, c);
    }
}
