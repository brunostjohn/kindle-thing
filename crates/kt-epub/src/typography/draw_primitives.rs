use image::{Rgb, RgbImage};

pub(super) fn fill_rect(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
    let max_x = x1.min(img.width());
    let max_y = y1.min(img.height());
    for py in y0..max_y {
        for px in x0..max_x {
            img.put_pixel(px, py, color);
        }
    }
}

pub(super) fn fill_rounded_rect(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    color: Rgb<u8>,
) {
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        fill_rect(img, x0, y0, x1, y1, color);
        return;
    }
    let max_x = x1.min(img.width());
    let max_y = y1.min(img.height());
    for py in y0..max_y {
        let inset = if py == y0 || py + 1 == max_y { 1 } else { 0 };
        for px in (x0 + inset)..max_x.saturating_sub(inset) {
            img.put_pixel(px, py, color);
        }
    }
}

pub(super) fn draw_rect_outline(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    color: Rgb<u8>,
) {
    draw_hline(img, x0, x1, y0, color);
    draw_hline(img, x0, x1, y1, color);
    let max_y = y1.min(img.height().saturating_sub(1));
    for py in y0..=max_y {
        if x0 < img.width() {
            img.put_pixel(x0, py, color);
        }
        if x1 < img.width() {
            img.put_pixel(x1, py, color);
        }
    }
}

pub(super) fn draw_rounded_outline(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    color: Rgb<u8>,
) {
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        draw_rect_outline(img, x0, y0, x1, y1, color);
        return;
    }
    let rx1 = x1.min(img.width().saturating_sub(1));
    let ry1 = y1.min(img.height().saturating_sub(1));
    draw_hline(img, x0 + 1, rx1.saturating_sub(1), y0, color);
    draw_hline(img, x0 + 1, rx1.saturating_sub(1), ry1, color);
    for py in (y0 + 1)..ry1 {
        if x0 < img.width() {
            img.put_pixel(x0, py, color);
        }
        if rx1 < img.width() {
            img.put_pixel(rx1, py, color);
        }
    }
}

pub(super) fn draw_hline(img: &mut RgbImage, x0: u32, x1: u32, y: u32, color: Rgb<u8>) {
    if y >= img.height() {
        return;
    }
    let max_x = x1.min(img.width().saturating_sub(1));
    for px in x0..=max_x {
        img.put_pixel(px, y, color);
    }
}
