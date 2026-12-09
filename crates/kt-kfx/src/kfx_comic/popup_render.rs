use image::RgbImage;
use kt_kvg::{kvg::KvgPath, kvg_math_font::lookup_math_glyph};

/// Normalize Unicode typography/accents for STIX Two popup card rendering so every character
/// resolves cleanly to a filled STIX Two vector outline.
pub(super) fn normalize_popup_char(ch: char) -> char {
    if lookup_math_glyph(ch, false).is_some() {
        return ch;
    }
    match ch {
        'À'..='Å' => 'A',
        'à'..='å' => 'a',
        'Ç' => 'C',
        'ç' => 'c',
        'È'..='Ë' => 'E',
        'è'..='ë' => 'e',
        'Ì'..='Ï' => 'I',
        'ì'..='ï' => 'i',
        'Ñ' => 'N',
        'ñ' => 'n',
        'Ò'..='Ö' | 'Ø' => 'O',
        'ò'..='ö' | 'ø' => 'o',
        'Ù'..='Ü' => 'U',
        'ù'..='ü' => 'u',
        'Ý' => 'Y',
        'ý' | 'ÿ' => 'y',
        '—' | '–' => '−',
        '‘' | '’' => '\'',
        '“' | '”' => '"',
        '…' => '.',
        '•' => '·',
        other => other,
    }
}

/// Advance width in 1000-UPM font units for a single character rendered with STIX Two outlines.
fn stix_char_advance_upm(ch: char) -> f64 {
    if ch.is_whitespace() {
        return 260.0;
    }
    let mapped = normalize_popup_char(ch);
    lookup_math_glyph(mapped, false)
        .map(|(g, _)| g.adv.max(180) as f64)
        .unwrap_or(520.0)
}

/// Measure a string's advance width in logical pixels at `font_px` em size.
fn measure_stix_text_px(text: &str, font_px: f64) -> f64 {
    text.chars()
        .map(|c| stix_char_advance_upm(c) * (font_px / 1000.0))
        .sum()
}

/// Word-wrap `text` to fit within `max_w_px` using exact STIX Two glyph advances.
pub(super) fn wrap_popup_text_stix(text: &str, font_px: f64, max_w_px: f64) -> Vec<String> {
    let space_w = 260.0 * (font_px / 1000.0);
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        let mut cur_w = 0.0;
        for word in para.split_whitespace() {
            let ww = measure_stix_text_px(word, font_px);
            if cur.is_empty() {
                if ww <= max_w_px {
                    cur.push_str(word);
                    cur_w = ww;
                } else {
                    // Break oversized unbroken token gracefully across lines
                    for ch in word.chars() {
                        let cw = stix_char_advance_upm(ch) * (font_px / 1000.0);
                        if !cur.is_empty() && cur_w + cw > max_w_px {
                            lines.push(std::mem::take(&mut cur));
                            cur_w = 0.0;
                        }
                        cur.push(ch);
                        cur_w += cw;
                    }
                }
            } else if cur_w + space_w + ww <= max_w_px {
                cur.push(' ');
                cur.push_str(word);
                cur_w += space_w + ww;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur.push_str(word);
                cur_w = ww;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub(super) type AsciiStixGlyph = Option<(i16, KvgPath)>;

/// Cached ASCII (`0..128`) STIX Two glyphs and pre-built `KvgPath`s for popup card rendering.
pub(super) fn stix_ascii_glyph_cache() -> &'static [AsciiStixGlyph; 128] {
    static CACHE: std::sync::OnceLock<Box<[AsciiStixGlyph; 128]>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut arr: Vec<AsciiStixGlyph> = Vec::with_capacity(128);
        for code in 0u8..128 {
            let ch = normalize_popup_char(code as char);
            let entry = lookup_math_glyph(ch, false).map(|(g, _)| (g.adv, g.to_kvg_path()));
            arr.push(entry);
        }
        arr.into_boxed_slice().try_into().ok().unwrap()
    })
}

pub(super) struct PopupRasterScratch {
    pub(super) points: Vec<(f64, f64)>,
    pub(super) ring_ranges: Vec<(usize, usize)>,
    pub(super) scan_bins: Vec<Vec<(f64, i32)>>,
}

impl PopupRasterScratch {
    pub(super) fn new() -> Self {
        Self {
            points: Vec::with_capacity(256),
            ring_ranges: Vec::with_capacity(8),
            scan_bins: Vec::new(),
        }
    }
}

/// Flatten a `KvgPath` (`0=M, 1=L, 2=Q, 3=C, 4=Z`) into closed polygon rings in reusable flat buffers
/// scaled and translated to `(ox, baseline_y)` in target pixel coordinates (exact same IEEE-754 math).
pub(super) fn flatten_kvg_glyph_rings_into(
    path: &KvgPath,
    ox: f64,
    baseline_y: f64,
    scale: f64,
    points: &mut Vec<(f64, f64)>,
    ring_ranges: &mut Vec<(usize, usize)>,
) {
    points.clear();
    ring_ranges.clear();
    let d = &path.0;
    let mut ring_start = 0usize;
    let mut cur = (0.0f64, 0.0f64);
    let mut start = (0.0f64, 0.0f64);
    let mut i = 0usize;
    while i < d.len() {
        match d[i] as i32 {
            0 if i + 2 < d.len() => {
                if points.len() - ring_start >= 3 {
                    ring_ranges.push((ring_start, points.len()));
                    ring_start = points.len();
                } else {
                    points.truncate(ring_start);
                }
                let pt = (ox + d[i + 1] * scale, baseline_y + d[i + 2] * scale);
                points.push(pt);
                cur = pt;
                start = pt;
                i += 3;
            }
            1 if i + 2 < d.len() => {
                let pt = (ox + d[i + 1] * scale, baseline_y + d[i + 2] * scale);
                points.push(pt);
                cur = pt;
                i += 3;
            }
            2 if i + 4 < d.len() => {
                let c = (ox + d[i + 1] * scale, baseline_y + d[i + 2] * scale);
                let p = (ox + d[i + 3] * scale, baseline_y + d[i + 4] * scale);
                const STEPS: usize = 8;
                for s in 1..=STEPS {
                    let t = s as f64 / STEPS as f64;
                    let mt = 1.0 - t;
                    let x = mt * mt * cur.0 + 2.0 * mt * t * c.0 + t * t * p.0;
                    let y = mt * mt * cur.1 + 2.0 * mt * t * c.1 + t * t * p.1;
                    points.push((x, y));
                }
                cur = p;
                i += 5;
            }
            3 if i + 6 < d.len() => {
                let c1 = (ox + d[i + 1] * scale, baseline_y + d[i + 2] * scale);
                let c2 = (ox + d[i + 3] * scale, baseline_y + d[i + 4] * scale);
                let p = (ox + d[i + 5] * scale, baseline_y + d[i + 6] * scale);
                const STEPS: usize = 10;
                for s in 1..=STEPS {
                    let t = s as f64 / STEPS as f64;
                    let mt = 1.0 - t;
                    let mt2 = mt * mt;
                    let t2 = t * t;
                    let x = mt2 * mt * cur.0
                        + 3.0 * mt2 * t * c1.0
                        + 3.0 * mt * t2 * c2.0
                        + t2 * t * p.0;
                    let y = mt2 * mt * cur.1
                        + 3.0 * mt2 * t * c1.1
                        + 3.0 * mt * t2 * c2.1
                        + t2 * t * p.1;
                    points.push((x, y));
                }
                cur = p;
                i += 7;
            }
            4 => {
                if points.len() - ring_start >= 3 {
                    if (cur.0 - start.0).abs() > 1e-6 || (cur.1 - start.1).abs() > 1e-6 {
                        points.push(start);
                    }
                    ring_ranges.push((ring_start, points.len()));
                    ring_start = points.len();
                } else {
                    points.truncate(ring_start);
                }
                cur = start;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if points.len() - ring_start >= 3 {
        ring_ranges.push((ring_start, points.len()));
    }
}

/// Edge-first scanline scatter non-zero winding rasterizer writing directly to `img`'s RGB slice.
pub(super) fn rasterize_rings_nonzero_fast(
    img: &mut RgbImage,
    points: &[(f64, f64)],
    ring_ranges: &[(usize, usize)],
    scan_bins: &mut Vec<Vec<(f64, i32)>>,
    color: [u8; 3],
) {
    let (w_u32, h_u32) = img.dimensions();
    if ring_ranges.is_empty() || w_u32 == 0 || h_u32 == 0 {
        return;
    }
    let w = w_u32 as usize;
    let h = h_u32 as usize;

    let mut y_min_f = f64::INFINITY;
    let mut y_max_f = f64::NEG_INFINITY;
    for &(r0, r1) in ring_ranges {
        for &(_, y) in &points[r0..r1] {
            y_min_f = y_min_f.min(y);
            y_max_f = y_max_f.max(y);
        }
    }
    let y0 = (y_min_f.floor() as i32).max(0) as usize;
    let y1 = (y_max_f.ceil() as i32).min(h as i32 - 1);
    if y1 < y0 as i32 {
        return;
    }
    let y1 = y1 as usize;
    let span_h = y1 - y0 + 1;
    if scan_bins.len() < span_h {
        scan_bins.resize_with(span_h, || Vec::with_capacity(8));
    }
    for bin in &mut scan_bins[..span_h] {
        bin.clear();
    }

    for &(r0, r1) in ring_ranges {
        let ring = &points[r0..r1];
        let n = ring.len();
        if n < 2 {
            continue;
        }
        for k in 0..n {
            let (ax, ay) = ring[k];
            let (bx, by) = ring[if k + 1 == n { 0 } else { k + 1 }];
            if ay < by {
                let sy0 = ((ay - 0.5).ceil() as i32).max(y0 as i32);
                let sy1 = ((by - 0.5).floor() as i32).min(y1 as i32);
                if sy0 <= sy1 {
                    for yi in sy0..=sy1 {
                        let sy = yi as f64 + 0.5;
                        if ay <= sy && by > sy {
                            let x = ax + ((sy - ay) / (by - ay)) * (bx - ax);
                            scan_bins[yi as usize - y0].push((x, 1));
                        }
                    }
                }
            } else if by < ay {
                let sy0 = ((by - 0.5).ceil() as i32).max(y0 as i32);
                let sy1 = ((ay - 0.5).floor() as i32).min(y1 as i32);
                if sy0 <= sy1 {
                    for yi in sy0..=sy1 {
                        let sy = yi as f64 + 0.5;
                        if by <= sy && ay > sy {
                            let x = bx + ((sy - by) / (ay - by)) * (ax - bx);
                            scan_bins[yi as usize - y0].push((x, -1));
                        }
                    }
                }
            }
        }
    }

    let raw: &mut [u8] = img.as_mut();
    let row_stride = w * 3;
    let max_x = w as i32 - 1;
    for (dy, crossings) in scan_bins[..span_h].iter_mut().enumerate() {
        if crossings.len() < 2 {
            continue;
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        let row = &mut raw[(y0 + dy) * row_stride..(y0 + dy + 1) * row_stride];
        let mut winding = 0i32;
        for pair in crossings.windows(2) {
            winding += pair[0].1;
            if winding != 0 {
                let x_start = (pair[0].0.ceil() as i32).max(0);
                let x_end = (pair[1].0.floor() as i32).min(max_x);
                if x_end >= x_start {
                    let s = x_start as usize * 3;
                    let e = (x_end as usize + 1) * 3;
                    for px in row[s..e].as_chunks_mut::<3>().0 {
                        *px = color;
                    }
                }
            }
        }
    }
}

#[inline]
pub(super) fn fill_rgb_rect(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    color: [u8; 3],
) {
    let w = img.width() as usize;
    let raw: &mut [u8] = img.as_mut();
    let row_stride = w * 3;
    let xs = x0 as usize * 3;
    let xe = x1 as usize * 3;
    for y in y0 as usize..y1 as usize {
        for px in raw[y * row_stride + xs..y * row_stride + xe]
            .as_chunks_mut::<3>()
            .0
        {
            *px = color;
        }
    }
}
