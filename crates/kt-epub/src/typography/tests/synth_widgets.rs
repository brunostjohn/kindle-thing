use crate::typography::draw_primitives::{draw_rounded_outline, fill_rect, fill_rounded_rect};
use image::{Rgb, RgbImage};

pub(super) struct PreviewPalette {
    pub(super) paper: Rgb<u8>,
    pub(super) outer_border: Rgb<u8>,
    pub(super) margin_guide: Rgb<u8>,
    pub(super) ink: Rgb<u8>,
    pub(super) ink_soft: Rgb<u8>,
    pub(super) muted: Rgb<u8>,
    pub(super) accent: Rgb<u8>,
    pub(super) dropcap_bg: Rgb<u8>,
    pub(super) dropcap_border: Rgb<u8>,
    pub(super) code_bg: Rgb<u8>,
    pub(super) code_bg_subtle: Rgb<u8>,
    pub(super) code_border: Rgb<u8>,
    pub(super) code_ink: Rgb<u8>,
    pub(super) code_kw: Rgb<u8>,
}

pub(super) const EINK_PALETTE: PreviewPalette = PreviewPalette {
    paper: Rgb([245, 241, 232]),
    outer_border: Rgb([212, 205, 192]),
    margin_guide: Rgb([232, 226, 214]),
    ink: Rgb([42, 39, 35]),
    ink_soft: Rgb([82, 78, 72]),
    muted: Rgb([148, 140, 128]),
    accent: Rgb([118, 108, 94]),
    dropcap_bg: Rgb([235, 228, 214]),
    dropcap_border: Rgb([176, 166, 150]),
    code_bg: Rgb([236, 232, 223]),
    code_bg_subtle: Rgb([240, 236, 227]),
    code_border: Rgb([180, 173, 162]),
    code_ink: Rgb([58, 62, 68]),
    code_kw: Rgb([86, 104, 128]),
};

pub(super) struct TextLineSpec<'a> {
    pub(super) x0: u32,
    pub(super) x1: u32,
    pub(super) y: u32,
    pub(super) bar_h: u32,
    pub(super) justified: bool,
    pub(super) tracking_px: u32,
    pub(super) words: &'a [u32],
    pub(super) ink: Rgb<u8>,
    pub(super) ink_soft: Rgb<u8>,
}

pub(super) fn draw_simulated_text_line(img: &mut RgbImage, spec: TextLineSpec<'_>) {
    if spec.x1 <= spec.x0 + 8 || spec.words.is_empty() {
        return;
    }
    let avail = spec.x1 - spec.x0;
    let base_gap = 4u32 + spec.tracking_px;

    let mut fitted: Vec<u32> = Vec::with_capacity(spec.words.len());
    let mut used = 0u32;
    for &w in spec.words {
        let w_tracked = w + (w / 10) * spec.tracking_px;
        let next_used = if fitted.is_empty() {
            w_tracked
        } else {
            used + base_gap + w_tracked
        };
        if next_used > avail && !fitted.is_empty() {
            break;
        }
        fitted.push(w_tracked.min(avail));
        used = next_used;
    }
    if fitted.is_empty() {
        return;
    }

    let extra_space = if spec.justified && fitted.len() > 1 && avail > used {
        avail - used
    } else {
        0
    };
    let gaps = (fitted.len() - 1) as u32;

    let mut x = spec.x0;
    for (i, &w) in fitted.iter().enumerate() {
        let end_x = (x + w).min(spec.x1);
        draw_word_bar(
            img,
            x,
            end_x,
            spec.y,
            spec.bar_h,
            spec.tracking_px,
            spec.ink,
            spec.ink_soft,
        );
        if i + 1 < fitted.len() {
            let bonus = match (extra_space.checked_div(gaps), extra_space.checked_rem(gaps)) {
                (Some(q), Some(r)) => q + u32::from((i as u32) < r),
                _ => 0,
            };
            x = end_x.saturating_add(base_gap + bonus);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_word_bar(
    img: &mut RgbImage,
    x0: u32,
    x1: u32,
    y: u32,
    bar_h: u32,
    tracking_px: u32,
    ink: Rgb<u8>,
    ink_soft: Rgb<u8>,
) {
    let w = img.width();
    let h = img.height();
    let x_end = x1.min(w);
    let stride = if tracking_px > 0 {
        (5u32 + tracking_px).max(5)
    } else {
        0
    };
    for dy in 0..bar_h {
        let py = y + dy;
        if py >= h {
            break;
        }
        let color = if bar_h >= 3 && dy == bar_h - 1 {
            ink_soft
        } else {
            ink
        };
        for px in x0..x_end {
            if stride > 0 && ((px - x0) % stride) >= stride - tracking_px.min(2) {
                continue;
            }
            img.put_pixel(px, py, color);
        }
    }
}

pub(super) fn draw_drop_cap_box(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    pal: &PreviewPalette,
) {
    let x1 = x0 + w;
    let y1 = y0 + h;
    fill_rounded_rect(img, x0, y0, x1, y1, pal.dropcap_bg);
    draw_rounded_outline(img, x0, y0, x1, y1, pal.dropcap_border);

    let pad = (w / 5).max(3);
    let top_y = y0 + pad;
    let bot_y = y1.saturating_sub(pad);
    let left_x = x0 + pad;
    let right_x = x1.saturating_sub(pad);
    let mid_x = (x0 + x1) / 2;

    fill_rect(img, left_x, top_y, right_x, top_y + 3, pal.ink);
    fill_rect(img, left_x, top_y + 3, left_x + 2, top_y + 5, pal.ink);
    fill_rect(
        img,
        right_x.saturating_sub(2),
        top_y + 3,
        right_x,
        top_y + 5,
        pal.ink,
    );
    fill_rect(
        img,
        mid_x.saturating_sub(1),
        top_y + 2,
        mid_x + 2,
        bot_y,
        pal.ink,
    );
    fill_rect(
        img,
        mid_x.saturating_sub(4),
        bot_y.saturating_sub(2),
        mid_x + 5,
        bot_y,
        pal.ink,
    );
}

pub(super) fn draw_text_5x7_left(
    img: &mut RgbImage,
    text: &str,
    mut x: u32,
    y: u32,
    color: Rgb<u8>,
) {
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            let py = y + row as u32;
            if py >= img.height() {
                break;
            }
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 != 0 {
                    let px = x + col;
                    if px < img.width() {
                        img.put_pixel(px, py, color);
                    }
                }
            }
        }
        x = x.saturating_add(6);
    }
}

pub(super) fn draw_text_5x7_centered(
    img: &mut RgbImage,
    text: &str,
    cx: u32,
    y: u32,
    color: Rgb<u8>,
) {
    let count = text.chars().count() as u32;
    let total_w = count.saturating_mul(6).saturating_sub(1);
    let x = cx.saturating_sub(total_w / 2);
    draw_text_5x7_left(img, text, x, y, color);
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0x00; 7],
    }
}
