use crate::{
    engine::{
        dual_reading::{
            SwitchMapping, build_dual_reading_orders, build_reading_order_switch_map,
            dual_reading_order_feature_entry,
        },
        filters::{resize_gray_slice_fast, resize_rgb_fast},
        images::{
            DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaBlob, MediaSpool, PreparedPage,
            check_cancelled, encode_opaque_jpeg_luma, encode_opaque_jpeg_rgb, fit_dimensions,
            flatten_to_rgb, into_flatten_to_rgb, is_cancelled,
        },
        ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
        kfx::{
            EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
            make_container_id,
        },
        panels::{DetectedPanel, PagePanelAnalysis, PanelRect, detect_panels_from_bytes},
    },
    settings::{ComicPanelMode, Settings},
};
use anyhow::{Context, Result, bail};
use image::{GenericImageView as _, RgbImage};
use pic_scale::ResamplingFunction;
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};
use uuid::Uuid;

const SID_RAW_MEDIA: u32 = 417;
const SID_ENTITY_MAP: u32 = 419;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 240;
/// Maximum pixel edge for the mandatory SD fallback JPEG stored on the primary `$164` (`$165`)
/// when an HDV tiled variant (`$635 yj.variants` -> `eN-hd` with 512×512 `$636` tiles) is present.
/// Matches Amazon's `KindleImageProcessor` (`<= 1920px` SD base + `512×512` pad-4 HD variant).
const HDV_SD_MAX_EDGE: u32 = 1920;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadSide {
    Single,
    Left,
    Right,
    Center,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComicTextPopup {
    pub ordinal: u32,
    pub source_rect: PanelRect,
    pub popup_rect: PanelRect,
    pub text: String,
    pub font_size_pt: u16,
    pub bg_argb: u32,
    pub fg_argb: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ComicPageAnnotations {
    pub panels: Vec<DetectedPanel>,
    pub backdrop_argb: Option<u32>,
    pub backdrop_opacity_pct: Option<u8>,
    pub popups: Vec<ComicTextPopup>,
    pub spread_side: Option<SpreadSide>,
    /// Optional reflowable text for this fixed-layout page (enables Switchable Dual Reading Order
    /// `$351`/`$701`/`$702` ONLY when `ComicKfxOptions::is_magazine` is `true`).
    pub reflow_text: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ComicExtraMetadata {
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub illustrator: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
    pub series_name: Option<String>,
    pub series_position: Option<String>,
    pub sort_title: Option<String>,
    pub author_sort: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ComicKfxOptions {
    pub panel_mode: ComicPanelMode,
    pub facing_pages: bool,
    pub webtoon_scroll: bool,
    pub hdv_tiles: bool,
    pub hdv_tile_threshold: u32,
    pub hdv_tile_size: u32,
    pub hdv_tile_padding: u32,
    pub thumbnails: bool,
    #[allow(dead_code)]
    pub auto_crop: bool,
    #[allow(dead_code)]
    pub max_crop_pct: f64,
    pub auto_contrast: bool,
    pub page_annotations: Vec<ComicPageAnnotations>,
    pub extra_metadata: ComicExtraMetadata,
    /// Optional custom cover JPEG bytes to embed as the book's `cover_image` resource (`e_cover`)
    /// inside the KFX container instead of defaulting to page 0 (`e0`).
    pub custom_cover_jpeg: Option<Vec<u8>>,
    /// Emit Kindle Magazine (`MAGZ` + `periodicals_generation_V2`) switchable dual reading orders
    /// (`$351` reflowable + `$701` fixed-layout + `$702` switch map) when `reflow_text` page
    /// annotations are present. Defaults to `false` because regular `PDOC`/`EBOK` fixed-layout
    /// books must emit a single `$351 default` reading order containing the illustrated plates.
    pub is_magazine: bool,
}

impl Default for ComicKfxOptions {
    fn default() -> Self {
        Self {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            webtoon_scroll: false,
            hdv_tiles: false,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
            thumbnails: true,
            auto_crop: false,
            max_crop_pct: 5.0,
            auto_contrast: false,
            page_annotations: Vec::new(),
            extra_metadata: ComicExtraMetadata::default(),
            custom_cover_jpeg: None,
            is_magazine: false,
        }
    }
}

impl ComicKfxOptions {
    #[allow(dead_code)]
    pub fn from_settings(settings: &Settings, panel_mode: ComicPanelMode) -> Self {
        let facing = settings.facing_pages && !settings.webtoon_scroll;
        Self {
            panel_mode,
            facing_pages: facing,
            webtoon_scroll: settings.webtoon_scroll,
            hdv_tiles: settings.hdv_tiles,
            thumbnails: settings.thumbnails,
            auto_crop: settings.crop_margins,
            auto_contrast: settings.auto_contrast,
            ..Default::default()
        }
    }

    /// Plain 1:1 fixed-layout comic options matching legacy single-page tests.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn plain_single_pages() -> Self {
        Self {
            panel_mode: ComicPanelMode::Off,
            facing_pages: false,
            webtoon_scroll: false,
            hdv_tiles: false,
            thumbnails: false,
            auto_crop: false,
            auto_contrast: false,
            ..Default::default()
        }
    }
}

struct PageDerivedAssets {
    panels: Vec<DetectedPanel>,
    backdrop_argb: u32,
    backdrop_opacity_pct: u8,
    thumbnail_jpeg: Option<(MediaBlob, u32, u32)>,
    hdv_tiles: Option<HdvTiledPage>,
}

/// Deduplication key for top-level Amazon Guided View & Text Popup `$157` style fragments (`s_gv_N`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GvStyleKey {
    top: i64,
    left: i64,
    width: i64,
    height: i64,
    clip: bool,
    /// Optional `($70 fill_color, $72 fill_opacity_pct)` pair:
    /// - Backdrop box: `Some((0, 100))` -> `$70: 0`, `$72: 1`
    fill: Option<(u32, u8)>,
}

/// Normalize Unicode typography/accents for STIX Two popup card rendering so every character
/// resolves cleanly to a filled STIX Two vector outline.
fn normalize_popup_char(ch: char) -> char {
    if crate::engine::kvg_math_font::lookup_math_glyph(ch, false).is_some() {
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
    crate::engine::kvg_math_font::lookup_math_glyph(mapped, false)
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
fn wrap_popup_text_stix(text: &str, font_px: f64, max_w_px: f64) -> Vec<String> {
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

type AsciiStixGlyph = Option<(i16, crate::engine::kvg::KvgPath)>;

/// Cached ASCII (`0..128`) STIX Two glyphs and pre-built `KvgPath`s for popup card rendering.
fn stix_ascii_glyph_cache() -> &'static [AsciiStixGlyph; 128] {
    static CACHE: std::sync::OnceLock<Box<[AsciiStixGlyph; 128]>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut arr: Vec<AsciiStixGlyph> = Vec::with_capacity(128);
        for code in 0u8..128 {
            let ch = normalize_popup_char(code as char);
            let entry = crate::engine::kvg_math_font::lookup_math_glyph(ch, false)
                .map(|(g, _)| (g.adv, g.to_kvg_path()));
            arr.push(entry);
        }
        arr.into_boxed_slice().try_into().ok().unwrap()
    })
}

struct PopupRasterScratch {
    points: Vec<(f64, f64)>,
    ring_ranges: Vec<(usize, usize)>,
    scan_bins: Vec<Vec<(f64, i32)>>,
}

impl PopupRasterScratch {
    fn new() -> Self {
        Self {
            points: Vec::with_capacity(256),
            ring_ranges: Vec::with_capacity(8),
            scan_bins: Vec::new(),
        }
    }
}

/// Flatten a `KvgPath` (`0=M, 1=L, 2=Q, 3=C, 4=Z`) into closed polygon rings in reusable flat buffers
/// scaled and translated to `(ox, baseline_y)` in target pixel coordinates (exact same IEEE-754 math).
fn flatten_kvg_glyph_rings_into(
    path: &crate::engine::kvg::KvgPath,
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
fn rasterize_rings_nonzero_fast(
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
fn fill_rgb_rect(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: [u8; 3]) {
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

/// Render a `ComicTextPopup` into a crisp, 2x-supersampled anti-aliased editorial JPEG card
/// using authentic filled STIX Two vector serif outlines (`kvg_math_font`), matching Amazon's
/// `TargetPanelPopupTransformer` (`com.amazon.adapter.common.l.a.V` — rasterized popup image
/// inside a 3-level `$439 -> [$270 backdrop, $270 clip -> $271]` required by KRF4's
/// `OrdinalPageStateSet::parseRegion`).
fn render_popup_card_jpeg(popup: &ComicTextPopup) -> Option<(Vec<u8>, u32, u32)> {
    let text = popup.text.trim();
    if text.is_empty() {
        return None;
    }

    let card_w: u32 = 920;
    let pad_x: f64 = 56.0;
    let pad_top: f64 = 58.0;
    let pad_bottom: f64 = 52.0;
    let max_text_w = (card_w as f64) - 2.0 * pad_x;

    let mut chosen_font = 38.0f64;
    let mut lines = wrap_popup_text_stix(text, chosen_font, max_text_w);
    for &candidate in &[34.0f64, 30.0, 26.0] {
        if lines.len() <= 7 {
            break;
        }
        chosen_font = candidate;
        lines = wrap_popup_text_stix(text, chosen_font, max_text_w);
    }

    let line_h = (chosen_font * 1.42).round();
    let ascender = chosen_font * 0.74;
    let text_block_h = if lines.is_empty() {
        line_h
    } else {
        (lines.len() as f64 - 1.0) * line_h + chosen_font * 1.15
    };
    let raw_h = (pad_top + text_block_h + pad_bottom).round() as u32;
    let card_h = (raw_h.clamp(280, 1240) + 1) & !1;

    let ss_w = card_w * 2;
    let ss_h = card_h * 2;

    let bg_r = ((popup.bg_argb >> 16) & 0xFF) as u8;
    let bg_g = ((popup.bg_argb >> 8) & 0xFF) as u8;
    let bg_b = (popup.bg_argb & 0xFF) as u8;
    let bg_rgb = if bg_r == 255 && bg_g == 255 && bg_b == 255 {
        image::Rgb([255, 253, 247])
    } else {
        image::Rgb([bg_r, bg_g, bg_b])
    };
    let fg_rgb = [
        ((popup.fg_argb >> 16) & 0xFF) as u8,
        ((popup.fg_argb >> 8) & 0xFF) as u8,
        (popup.fg_argb & 0xFF) as u8,
    ];
    let border_rgb = [30u8, 41, 59];
    let accent_rgb = [30u8, 58, 138];
    let hairline_rgb = [203u8, 213, 225];

    let mut canvas = RgbImage::from_pixel(ss_w, ss_h, bg_rgb);

    let bw = 8u32;
    fill_rgb_rect(&mut canvas, 0, 0, ss_w, bw, border_rgb);
    fill_rgb_rect(&mut canvas, 0, ss_h - bw, ss_w, ss_h, border_rgb);
    fill_rgb_rect(&mut canvas, 0, bw, bw, ss_h - bw, border_rgb);
    fill_rgb_rect(&mut canvas, ss_w - bw, bw, ss_w, ss_h - bw, border_rgb);

    fill_rgb_rect(
        &mut canvas,
        bw,
        bw,
        ss_w - bw,
        (bw + 16).min(ss_h - bw),
        accent_rgb,
    );

    let inset = bw + 24;
    if ss_w > inset * 2 + 4 && ss_h > inset * 2 + 24 {
        let top_in = bw + 32;
        let bot_in = ss_h - inset;
        let left_in = inset;
        let right_in = ss_w - inset;
        fill_rgb_rect(
            &mut canvas,
            left_in,
            top_in,
            right_in,
            top_in + 2,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            left_in,
            bot_in - 2,
            right_in,
            bot_in,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            left_in,
            top_in,
            left_in + 2,
            bot_in,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            right_in - 2,
            top_in,
            right_in,
            bot_in,
            hairline_rgb,
        );
    }

    let inner_top = (bw + 32) as f64 / 2.0;
    let inner_bot = (ss_h - inset) as f64 / 2.0;
    let start_y = inner_top + ((inner_bot - inner_top - text_block_h).max(16.0) * 0.5);

    let font_ss = chosen_font * 2.0;
    let kvg_scale = font_ss / (1000.0 * crate::engine::kvg_math_font::STIX_TO_KVG);
    let space_adv_ss = 260.0 * (font_ss / 1000.0);
    let ascii_cache = stix_ascii_glyph_cache();
    let mut scratch = PopupRasterScratch::new();

    for (line_idx, line) in lines.iter().enumerate() {
        let baseline_ss = (start_y + ascender + (line_idx as f64) * line_h) * 2.0;
        let mut pen_x = pad_x * 2.0;
        for ch in line.chars() {
            if ch.is_whitespace() {
                pen_x += space_adv_ss;
                continue;
            }
            if ch.is_ascii() {
                if let Some((adv, ref path)) = ascii_cache[ch as usize] {
                    flatten_kvg_glyph_rings_into(
                        path,
                        pen_x,
                        baseline_ss,
                        kvg_scale,
                        &mut scratch.points,
                        &mut scratch.ring_ranges,
                    );
                    rasterize_rings_nonzero_fast(
                        &mut canvas,
                        &scratch.points,
                        &scratch.ring_ranges,
                        &mut scratch.scan_bins,
                        fg_rgb,
                    );
                    pen_x += (adv.max(180) as f64) * (font_ss / 1000.0);
                } else {
                    pen_x += space_adv_ss * 1.4;
                }
            } else {
                let mapped = normalize_popup_char(ch);
                if let Some((glyph, _)) =
                    crate::engine::kvg_math_font::lookup_math_glyph(mapped, false)
                {
                    let path = glyph.to_kvg_path();
                    flatten_kvg_glyph_rings_into(
                        &path,
                        pen_x,
                        baseline_ss,
                        kvg_scale,
                        &mut scratch.points,
                        &mut scratch.ring_ranges,
                    );
                    rasterize_rings_nonzero_fast(
                        &mut canvas,
                        &scratch.points,
                        &scratch.ring_ranges,
                        &mut scratch.scan_bins,
                        fg_rgb,
                    );
                    pen_x += (glyph.adv.max(180) as f64) * (font_ss / 1000.0);
                } else {
                    pen_x += space_adv_ss * 1.4;
                }
            }
        }
    }

    let final_img = crate::engine::filters::downsample_2x_triangle_rgb_exact(&canvas);
    let jpg = encode_opaque_jpeg_rgb(&final_img, 92).ok()?;
    Some((jpg, card_w, card_h))
}

/// Crop a `DetectedPanel` from a fixed-layout page image into a standalone crisp framed JPEG card
/// (`e_panel_{n}`) for `PopupPanelReadingViewController` (`TEXT_POPUP_EXPERIENCE`).
///
/// Kindle's `PopupPanelPageViewController` (`YJPageInflater::inflatePanelsToViews`) renders each
/// `$439` popup overlay with positive `(0, 0)` inner image offsets and mispositions or clips away
/// negative `top`/`left` crop offsets on lower panels. Pre-cropping panel cards with `(0, 0)` inner
/// offsets guarantees every image panel pops up dead-centered and unclipped alongside text popups.
fn crop_panel_popup_jpeg(page_rgb: &RgbImage, rect: PanelRect) -> Option<(Vec<u8>, u32, u32)> {
    let (pw, ph) = page_rgb.dimensions();
    if pw == 0 || ph == 0 || rect.width == 0 || rect.height == 0 {
        return None;
    }
    let x0 = rect.x.min(pw.saturating_sub(1));
    let y0 = rect.y.min(ph.saturating_sub(1));
    let cw = rect.width.min(pw.saturating_sub(x0)).max(1);
    let ch = rect.height.min(ph.saturating_sub(y0)).max(1);
    let border = 4u32;
    let out_w = cw + border * 2;
    let out_h = ch + border * 2;
    let mut framed = RgbImage::from_pixel(out_w, out_h, image::Rgb([30, 41, 59]));
    let src_raw = page_rgb.as_raw();
    let dst_raw: &mut [u8] = framed.as_mut();
    let src_stride = (pw as usize) * 3;
    let dst_stride = (out_w as usize) * 3;
    let row_bytes = (cw as usize) * 3;
    let x0_bytes = (x0 as usize) * 3;
    let bx_bytes = (border as usize) * 3;
    for dy in 0..(ch as usize) {
        let s_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
        let d_off = ((border as usize) + dy) * dst_stride + bx_bytes;
        dst_raw[d_off..d_off + row_bytes].copy_from_slice(&src_raw[s_off..s_off + row_bytes]);
    }
    let jpg = encode_opaque_jpeg_rgb(&framed, 92).ok()?;
    Some((jpg, out_w, out_h))
}

#[derive(Clone, Debug)]
pub(crate) struct HdvTiledPage {
    pub(crate) tile_w: u32,
    pub(crate) tile_h: u32,
    pub(crate) padding: u32,
    pub(crate) rows: Vec<Vec<MediaBlob>>,
    /// Mandatory SD fallback JPEG (`<= 1920px`) stored on the primary `$164` (`$165`) while
    /// the full-res tiled grid is emitted as a `$635 yj.variants` (`eN-hd`) `$164` resource.
    pub(crate) sd_fallback: (MediaBlob, u32, u32),
}

impl HdvTiledPage {
    pub(crate) fn total_bytes(&self) -> u64 {
        self.sd_fallback.0.len()
            + self
                .rows
                .iter()
                .flat_map(|row| row.iter())
                .map(MediaBlob::len)
                .sum::<u64>()
    }
}

/// Optional Stage 1 precomputed Stage 2 assets (thumbnails, Guided View panels, HDV tiles)
/// carried alongside `PreparedPage` so Stage 2 avoids re-decoding pages that Stage 1 already
/// decoded in RAM.
#[derive(Clone, Debug, Default)]
pub(crate) struct PrecomputedPageAssets {
    pub(crate) thumbnail_jpeg: Option<(MediaBlob, u32, u32)>,
    pub(crate) panels: Option<PagePanelAnalysis>,
    pub(crate) hdv_tiles: Option<HdvTiledPage>,
}

enum SectionPlan {
    Single {
        page_idx: usize,
        is_dps: bool,
    },
    /// True Amazon KFX facing-page spread (`$156: $438 facing_page` on `$260` with NO `$66`/`$67`/`$140`,
    /// and EXACTLY TWO `$156: $326 scale_fit` child containers in the `$259` storyline).
    /// Renders 1 full-screen scaled page per turn in portrait and 2 facing pages side-by-side in landscape.
    FacingPair {
        first_idx: usize,
        second_idx: usize,
    },
}

fn build_section_plans(
    pages: &[PreparedPage],
    annotations: &[ComicPageAnnotations],
    facing_pages: bool,
    rtl: bool,
) -> Vec<SectionPlan> {
    if !facing_pages || pages.len() < 2 {
        return (0..pages.len())
            .map(|i| {
                let wide = pages[i].width * 10 > pages[i].height * 11;
                let explicit_dps = annotations
                    .get(i)
                    .and_then(|a| a.spread_side)
                    .is_some_and(|s| s == SpreadSide::Center);
                SectionPlan::Single {
                    page_idx: i,
                    is_dps: i > 0 && (wide || explicit_dps),
                }
            })
            .collect();
    }

    let mut plans = Vec::with_capacity(pages.len());
    let mut i = 0usize;
    let first_expected = if rtl {
        SpreadSide::Right
    } else {
        SpreadSide::Left
    };
    let second_expected = if rtl {
        SpreadSide::Left
    } else {
        SpreadSide::Right
    };
    while i < pages.len() {
        let side = annotations.get(i).and_then(|a| a.spread_side);
        let wide = pages[i].width * 10 > pages[i].height * 11;
        // Cover (page 0) or wide double-page spreads stay standalone sections
        if i == 0 || wide || side == Some(SpreadSide::Center) || side == Some(SpreadSide::Single) {
            plans.push(SectionPlan::Single {
                page_idx: i,
                is_dps: i > 0 && (wide || side == Some(SpreadSide::Center)),
            });
            i += 1;
            continue;
        }

        // Pair consecutive portrait interior pages into a true 2-child `$438 facing_page` section
        // (respecting explicit EPUB spread sides when present).
        if i + 1 < pages.len() {
            let next_side = annotations.get(i + 1).and_then(|a| a.spread_side);
            let next_wide = pages[i + 1].width * 10 > pages[i + 1].height * 11;
            let side_allows_first = side.is_none() || side == Some(first_expected);
            let next_allows_second = next_side.is_none() || next_side == Some(second_expected);
            if !next_wide
                && next_side != Some(SpreadSide::Center)
                && next_side != Some(SpreadSide::Single)
                && side_allows_first
                && next_allows_second
            {
                plans.push(SectionPlan::FacingPair {
                    first_idx: i,
                    second_idx: i + 1,
                });
                i += 2;
                continue;
            }
        }

        // Unpaired trailing, pre-DPS, or lone explicit-side portrait page stays a clean standalone
        // centered `scale_fit` page (never inserts empty blank pages in portrait mode).
        plans.push(SectionPlan::Single {
            page_idx: i,
            is_dps: false,
        });
        i += 1;
    }
    plans
}

fn store_tile_rows(
    encoded_rows: Vec<Vec<Vec<u8>>>,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<Vec<Vec<MediaBlob>>> {
    if let Some(spool_lock) = spool {
        let mut guard = spool_lock.lock().ok()?;
        let mut rows = Vec::with_capacity(encoded_rows.len());
        for encoded_row in encoded_rows {
            let mut row_blobs = Vec::with_capacity(encoded_row.len());
            for tile_bytes in encoded_row {
                row_blobs.push(guard.store(tile_bytes).ok()?);
            }
            rows.push(row_blobs);
        }
        Some(rows)
    } else {
        Some(
            encoded_rows
                .into_iter()
                .map(|row| row.into_iter().map(MediaBlob::Memory).collect())
                .collect(),
        )
    }
}

pub(crate) fn generate_hdv_tiles_from_rgb(
    rgb: &RgbImage,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    let (img_w, img_h) = rgb.dimensions();
    if img_w == 0 || img_h == 0 || tile_w == 0 || tile_h == 0 {
        return None;
    }
    let ncols = img_w.div_ceil(tile_w);
    let nrows = img_h.div_ceil(tile_h);
    if ncols <= 1 && nrows <= 1 {
        return None;
    }

    let src_raw = rgb.as_raw();
    let src_stride = (img_w as usize) * 3;
    let total_tiles = (nrows as usize).saturating_mul(ncols as usize);
    let max_tile_bytes = ((tile_w + 2 * padding) as usize)
        .saturating_mul((tile_h + 2 * padding) as usize)
        .saturating_mul(3);

    let encode_one_tile = |y: u32, x: u32, tile_scratch: &mut Vec<u8>| -> Option<Vec<u8>> {
        let top_pad = if y == 0 { 0 } else { padding };
        let bottom_pad = (padding as i64).min(img_h as i64 - (tile_h as i64) * (y as i64 + 1));
        let left_pad = if x == 0 { 0 } else { padding };
        let right_pad = (padding as i64).min(img_w as i64 - (tile_w as i64) * (x as i64 + 1));

        // Exact match for Amazon KFX / kfxlib combine_image_tiles formula:
        // expected_w = tile_w + left_pad + right_pad
        // expected_h = tile_h + top_pad + bottom_pad
        let x0 = (x * tile_w).saturating_sub(left_pad);
        let y0 = (y * tile_h).saturating_sub(top_pad);
        let cw = ((tile_w as i64) + (left_pad as i64) + right_pad).max(1) as u32;
        let ch = ((tile_h as i64) + (top_pad as i64) + bottom_pad).max(1) as u32;
        let cw = cw.min(img_w.saturating_sub(x0));
        let ch = ch.min(img_h.saturating_sub(y0));

        let row_bytes = (cw as usize) * 3;
        tile_scratch.clear();
        tile_scratch.reserve(row_bytes * (ch as usize));
        let x0_bytes = (x0 as usize) * 3;
        for dy in 0..(ch as usize) {
            let src_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
            tile_scratch.extend_from_slice(&src_raw[src_off..src_off + row_bytes]);
        }
        let sub = RgbImage::from_raw(cw, ch, std::mem::take(tile_scratch))?;
        let encoded = encode_opaque_jpeg_rgb(&sub, 88).ok()?;
        *tile_scratch = sub.into_raw();
        Some(encoded)
    };

    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let encode_sd_fallback = || -> Option<Vec<u8>> {
        if sd_w == img_w && sd_h == img_h {
            encode_opaque_jpeg_rgb(rgb, 88).ok()
        } else {
            let sd_rgb = resize_rgb_fast(rgb, sd_w, sd_h, ResamplingFunction::CatmullRom);
            encode_opaque_jpeg_rgb(&sd_rgb, 88).ok()
        }
    };

    let (encoded_rows, sd_bytes) = if total_tiles >= 8 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 4)
            .min(total_tiles / 2)
            .max(2);
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let tile_slots: Vec<Mutex<Option<Vec<u8>>>> =
            (0..total_tiles).map(|_| Mutex::new(None)).collect();
        let mut sd_result: Option<Vec<u8>> = None;

        std::thread::scope(|s| {
            let next_ref = &next_idx;
            let slots_ref = &tile_slots;
            let enc_tile_ref = &encode_one_tile;
            for _ in 0..workers {
                s.spawn(move || {
                    let mut scratch = Vec::with_capacity(max_tile_bytes);
                    loop {
                        let flat = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if flat >= total_tiles {
                            break;
                        }
                        let y = (flat / (ncols as usize)) as u32;
                        let x = (flat % (ncols as usize)) as u32;
                        let res = enc_tile_ref(y, x, &mut scratch);
                        *slots_ref[flat].lock().unwrap() = res;
                    }
                });
            }
            sd_result = encode_sd_fallback();
        });

        let mut rows_out: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);
        let mut slot_iter = tile_slots.into_iter();
        for _ in 0..nrows {
            let mut row_vec = Vec::with_capacity(ncols as usize);
            for _ in 0..ncols {
                let bytes = slot_iter.next()?.into_inner().ok()??;
                row_vec.push(bytes);
            }
            rows_out.push(row_vec);
        }
        (rows_out, sd_result?)
    } else {
        let mut tile_scratch: Vec<u8> = Vec::with_capacity(max_tile_bytes);
        let mut encoded_rows: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);
        for y in 0..nrows {
            let mut row_bytes_vec = Vec::with_capacity(ncols as usize);
            for x in 0..ncols {
                row_bytes_vec.push(encode_one_tile(y, x, &mut tile_scratch)?);
            }
            encoded_rows.push(row_bytes_vec);
        }
        (encoded_rows, encode_sd_fallback()?)
    };

    let rows = store_tile_rows(encoded_rows, spool)?;
    let sd_blob = store_blob(sd_bytes, spool)?;
    Some(HdvTiledPage {
        tile_w,
        tile_h,
        padding,
        rows,
        sd_fallback: (sd_blob, sd_w, sd_h),
    })
}

pub(crate) fn generate_hdv_tiles_from_luma(
    luma: &[u8],
    img_w: u32,
    img_h: u32,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    if img_w == 0
        || img_h == 0
        || tile_w == 0
        || tile_h == 0
        || (img_w as usize).checked_mul(img_h as usize) != Some(luma.len())
    {
        return None;
    }
    let ncols = img_w.div_ceil(tile_w);
    let nrows = img_h.div_ceil(tile_h);
    if ncols <= 1 && nrows <= 1 {
        return None;
    }

    let src_stride = img_w as usize;
    let max_tile_bytes =
        ((tile_w + 2 * padding) as usize).saturating_mul((tile_h + 2 * padding) as usize);
    let mut tile_scratch: Vec<u8> = Vec::with_capacity(max_tile_bytes);
    let mut encoded_rows: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);

    for y in 0..nrows {
        let top_pad = if y == 0 { 0 } else { padding };
        let bottom_pad = (padding as i64).min(img_h as i64 - (tile_h as i64) * (y as i64 + 1));
        let mut row_bytes_vec = Vec::with_capacity(ncols as usize);
        for x in 0..ncols {
            let left_pad = if x == 0 { 0 } else { padding };
            let right_pad = (padding as i64).min(img_w as i64 - (tile_w as i64) * (x as i64 + 1));

            let x0 = (x * tile_w).saturating_sub(left_pad);
            let y0 = (y * tile_h).saturating_sub(top_pad);
            let cw = ((tile_w as i64) + (left_pad as i64) + right_pad).max(1) as u32;
            let ch = ((tile_h as i64) + (top_pad as i64) + bottom_pad).max(1) as u32;
            let cw = cw.min(img_w.saturating_sub(x0));
            let ch = ch.min(img_h.saturating_sub(y0));

            let row_bytes = cw as usize;
            tile_scratch.clear();
            tile_scratch.reserve(row_bytes * (ch as usize));
            let x0_bytes = x0 as usize;
            for dy in 0..(ch as usize) {
                let src_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
                tile_scratch.extend_from_slice(&luma[src_off..src_off + row_bytes]);
            }
            let encoded = encode_opaque_jpeg_luma(&tile_scratch, cw, ch, 88).ok()?;
            row_bytes_vec.push(encoded);
        }
        encoded_rows.push(row_bytes_vec);
    }

    let rows = store_tile_rows(encoded_rows, spool)?;
    // Mandatory SD fallback (`<= 1920px`) for primary `$164` (`$165`) while full-res tiles live on `$635` variant
    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let sd_bytes = if sd_w == img_w && sd_h == img_h {
        encode_opaque_jpeg_luma(luma, img_w, img_h, 88).ok()?
    } else {
        let sd_gray = resize_gray_slice_fast(
            luma,
            img_w,
            img_h,
            sd_w,
            sd_h,
            ResamplingFunction::CatmullRom,
        );
        encode_opaque_jpeg_luma(sd_gray.as_raw(), sd_w, sd_h, 88).ok()?
    };
    let sd_blob = store_blob(sd_bytes, spool)?;
    Some(HdvTiledPage {
        tile_w,
        tile_h,
        padding,
        rows,
        sd_fallback: (sd_blob, sd_w, sd_h),
    })
}

fn generate_hdv_tiles(
    img: image::DynamicImage,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    match img {
        image::DynamicImage::ImageLuma8(gray) => {
            let (w, h) = gray.dimensions();
            generate_hdv_tiles_from_luma(gray.as_raw(), w, h, tile_w, tile_h, padding, spool)
        }
        other => {
            let rgb = into_flatten_to_rgb(other);
            generate_hdv_tiles_from_rgb(&rgb, tile_w, tile_h, padding, spool)
        }
    }
}

fn store_blob(bytes: Vec<u8>, spool: Option<&Mutex<MediaSpool>>) -> Option<MediaBlob> {
    if let Some(spool_lock) = spool {
        spool_lock.lock().ok()?.store(bytes).ok()
    } else {
        Some(MediaBlob::Memory(bytes))
    }
}

pub(crate) fn generate_page_thumbnail_from_rgb(
    rgb: &RgbImage,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let (bytes, tw, th) = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        let (tw, th) = fit_dimensions(w, h, THUMB_MAX_W, THUMB_MAX_H);
        let resized = resize_rgb_fast(rgb, tw, th, ResamplingFunction::Bilinear);
        (encode_opaque_jpeg_rgb(&resized, 75).ok()?, tw, th)
    } else {
        (encode_opaque_jpeg_rgb(rgb, 75).ok()?, w, h)
    };
    let blob = store_blob(bytes, spool)?;
    Some((blob, tw, th))
}

pub(crate) fn generate_page_thumbnail_from_luma(
    luma: &[u8],
    w: u32,
    h: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    if w == 0 || h == 0 || (w as usize).checked_mul(h as usize) != Some(luma.len()) {
        return None;
    }
    let (bytes, tw, th) = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        let (tw, th) = fit_dimensions(w, h, THUMB_MAX_W, THUMB_MAX_H);
        let resized = resize_gray_slice_fast(luma, w, h, tw, th, ResamplingFunction::Bilinear);
        (
            encode_opaque_jpeg_luma(resized.as_raw(), tw, th, 75).ok()?,
            tw,
            th,
        )
    } else {
        (encode_opaque_jpeg_luma(luma, w, h, 75).ok()?, w, h)
    };
    let blob = store_blob(bytes, spool)?;
    Some((blob, tw, th))
}

fn generate_page_thumbnail(
    img: &image::DynamicImage,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    match img {
        image::DynamicImage::ImageLuma8(gray) => {
            generate_page_thumbnail_from_luma(gray.as_raw(), w, h, spool)
        }
        image::DynamicImage::ImageRgb8(rgb) => generate_page_thumbnail_from_rgb(rgb, spool),
        other => {
            let rgb = flatten_to_rgb(other);
            generate_page_thumbnail_from_rgb(&rgb, spool)
        }
    }
}

fn feature_entry(ns: &str, name: &str, major: i128, minor: i128) -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String(ns.into())),
        (492, IonValue::String(name.into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![
                    (587, IonValue::Int(major)),
                    (588, IonValue::Int(minor)),
                ]),
            )]),
        ),
    ])
}

/// Multi-core bounded-RAM preprocessing pass for Guided View panels, HDV tiles, and page thumbnails.
/// Skips decoding any page whose requested assets were already precomputed during Stage 1, and
/// skips spawning the Stage 2 worker pool completely when every page is already satisfied.
fn derive_page_assets_parallel<F>(
    pages: &[PreparedPage],
    options: &ComicKfxOptions,
    rtl: bool,
    precomputed: Option<&mut [PrecomputedPageAssets]>,
    derived_spool: &Mutex<MediaSpool>,
    cancel: Option<&AtomicBool>,
    progress: &mut F,
) -> Result<(Vec<PageDerivedAssets>, bool)>
where
    F: FnMut(&str, f32),
{
    check_cancelled(cancel)?;
    let total = pages.len();
    let mut pre_vec: Vec<PrecomputedPageAssets> = match precomputed {
        Some(slice) => (0..total)
            .map(|i| slice.get_mut(i).map(std::mem::take).unwrap_or_default())
            .collect(),
        None => (0..total)
            .map(|_| PrecomputedPageAssets::default())
            .collect(),
    };

    let page_needs_decode = |i: usize, pre: &PrecomputedPageAssets| -> (bool, bool, bool) {
        let page = &pages[i];
        let ann = options.page_annotations.get(i);
        let has_preset_panels = ann.is_some_and(|a| !a.panels.is_empty());
        let need_detect = options.panel_mode == ComicPanelMode::GuidedView
            && !has_preset_panels
            && pre.panels.is_none();
        let tile_edge = options.hdv_tile_size.max(256);
        let need_tile = options.hdv_tiles
            && (page.width > options.hdv_tile_threshold
                || page.height > options.hdv_tile_threshold)
            && (page.width.div_ceil(tile_edge) > 1 || page.height.div_ceil(tile_edge) > 1)
            && pre.hdv_tiles.is_none();
        let need_thumb = options.thumbnails && pre.thumbnail_jpeg.is_none();
        (need_detect, need_thumb, need_tile)
    };

    let mut any_need_decode = false;
    let mut any_need_detect = false;
    let mut any_need_tile = false;
    for (i, pre) in pre_vec.iter().enumerate() {
        let (nd, nth, ntl) = page_needs_decode(i, pre);
        if nd || nth || ntl {
            any_need_decode = true;
            any_need_detect |= nd;
            any_need_tile |= ntl;
        }
    }

    if !any_need_decode {
        let assembled = (0..total)
            .map(|i| {
                let ann = options.page_annotations.get(i);
                let mut pre = std::mem::take(&mut pre_vec[i]);
                let preset_panels = ann.map(|a| a.panels.clone()).unwrap_or_default();
                let mut backdrop_argb = ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000);
                let mut backdrop_opacity_pct =
                    ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90);
                let panels = if !preset_panels.is_empty() {
                    preset_panels
                } else if options.panel_mode == ComicPanelMode::GuidedView
                    && let Some(analysis) = pre.panels.take()
                {
                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                        backdrop_argb = analysis.backdrop_argb;
                        backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                    }
                    analysis.panels
                } else {
                    Vec::new()
                };
                let thumbnail_jpeg = if options.thumbnails {
                    pre.thumbnail_jpeg.take()
                } else {
                    None
                };
                let hdv_tiles = if options.hdv_tiles {
                    pre.hdv_tiles.take()
                } else {
                    None
                };
                PageDerivedAssets {
                    panels,
                    backdrop_argb,
                    backdrop_opacity_pct,
                    thumbnail_jpeg,
                    hdv_tiles,
                }
            })
            .collect();
        return Ok((assembled, false));
    }

    let stage_label = if any_need_detect {
        "Detecting Guided View panels"
    } else if any_need_tile {
        "Generating HDV tiles & thumbnails"
    } else {
        "Generating page thumbnails"
    };

    progress(&format!("{stage_label} · page 1 of {total}"), 0.02);

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(1, 16)
        .min(total);

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let next_idx = AtomicUsize::new(0);
    let parallel_progress = crate::engine::progress::ParallelProgress::new(total, workers);
    let pre_slots: Vec<Mutex<PrecomputedPageAssets>> =
        pre_vec.into_iter().map(Mutex::new).collect();
    let slots: Vec<Mutex<Option<PageDerivedAssets>>> =
        (0..total).map(|_| Mutex::new(None)).collect();

    let mut worker_panicked = false;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next_idx;
            let prog_ref = &parallel_progress;
            let pre_slots_ref = &pre_slots;
            let slots_ref = &slots;
            let budget_ref = &budget;
            handles.push(scope.spawn(move || {
                let _worker_guard = prog_ref.worker_guard();
                let mut cached_spool_file: Option<(PathBuf, File)> = None;
                loop {
                    if is_cancelled(cancel) {
                        break;
                    }
                    let i = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if i >= total {
                        break;
                    }
                    let page = &pages[i];
                    let ann = options.page_annotations.get(i);
                    let mut pre = pre_slots_ref[i]
                        .lock()
                        .map(|mut g| std::mem::take(&mut *g))
                        .unwrap_or_default();
                    let preset_panels = ann.map(|a| a.panels.clone()).unwrap_or_default();

                    let mut backdrop_argb =
                        ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000);
                    let mut backdrop_opacity_pct =
                        ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90);
                    let has_precomputed_panels = pre.panels.is_some();
                    let mut panels = if !preset_panels.is_empty() {
                        preset_panels
                    } else if options.panel_mode == ComicPanelMode::GuidedView
                        && let Some(analysis) = pre.panels.take()
                    {
                        if ann.and_then(|a| a.backdrop_argb).is_none() {
                            backdrop_argb = analysis.backdrop_argb;
                            backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                        }
                        analysis.panels
                    } else {
                        Vec::new()
                    };
                    let mut thumbnail_jpeg = if options.thumbnails {
                        pre.thumbnail_jpeg.take()
                    } else {
                        None
                    };
                    let mut hdv_tiles = if options.hdv_tiles {
                        pre.hdv_tiles.take()
                    } else {
                        None
                    };

                    let need_detect = options.panel_mode == ComicPanelMode::GuidedView
                        && !has_precomputed_panels
                        && ann.is_none_or(|a| a.panels.is_empty());
                    let tile_edge = options.hdv_tile_size.max(256);
                    let need_tile = options.hdv_tiles
                        && hdv_tiles.is_none()
                        && (page.width > options.hdv_tile_threshold
                            || page.height > options.hdv_tile_threshold)
                        && (page.width.div_ceil(tile_edge) > 1
                            || page.height.div_ceil(tile_edge) > 1);
                    let need_thumb = options.thumbnails && thumbnail_jpeg.is_none();

                    if (need_detect || need_tile || need_thumb) && !is_cancelled(cancel) {
                        let est_bytes = (page.width as usize)
                            .saturating_mul(page.height as usize)
                            .saturating_mul(if need_tile { 6 } else { 4 });
                        let _permit = budget_ref.acquire(est_bytes);

                        if !is_cancelled(cancel)
                            && let Ok(bytes) = page.blob.read_cow_with_cache(&mut cached_spool_file)
                        {
                            if need_detect && !need_tile && !need_thumb {
                                if let Some(PagePanelAnalysis {
                                    panels: det,
                                    backdrop_argb: bg,
                                    backdrop_opacity_pct: op,
                                    ..
                                }) = detect_panels_from_bytes(&bytes, rtl)
                                {
                                    panels = det;
                                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                                        backdrop_argb = bg;
                                        backdrop_opacity_pct = op;
                                    }
                                }
                            } else if let Ok(img) = image::load_from_memory(&bytes) {
                                drop(bytes);
                                if need_detect && !is_cancelled(cancel) {
                                    let analysis =
                                        crate::engine::panels::detect_panels_from_image(&img, rtl);
                                    panels = analysis.panels;
                                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                                        backdrop_argb = analysis.backdrop_argb;
                                        backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                                    }
                                }
                                if need_thumb && !is_cancelled(cancel) {
                                    thumbnail_jpeg =
                                        generate_page_thumbnail(&img, Some(derived_spool));
                                }
                                if need_tile && !is_cancelled(cancel) {
                                    hdv_tiles = generate_hdv_tiles(
                                        img,
                                        tile_edge,
                                        tile_edge,
                                        options.hdv_tile_padding,
                                        Some(derived_spool),
                                    );
                                }
                            }
                        }
                    }

                    if let Ok(mut slot) = slots_ref[i].lock() {
                        *slot = Some(PageDerivedAssets {
                            panels,
                            backdrop_argb,
                            backdrop_opacity_pct,
                            thumbnail_jpeg,
                            hdv_tiles,
                        });
                    }
                    prog_ref.inc();
                }
            }));
        }

        parallel_progress.wait_and_report(
            cancel,
            crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
            |done, tot| {
                let frac = 0.02 + 0.36 * (done as f32 / tot as f32);
                progress(&format!("{stage_label} · page {done} of {tot}"), frac);
            },
        );

        for h in handles {
            if h.join().is_err() {
                worker_panicked = true;
            }
        }
    });

    check_cancelled(cancel)?;
    if worker_panicked {
        bail!("A background comic preprocessing worker panicked unexpectedly.");
    }

    let derived = slots
        .into_iter()
        .map(|m| {
            m.into_inner().ok().flatten().unwrap_or(PageDerivedAssets {
                panels: Vec::new(),
                backdrop_argb: 0xFF00_0000,
                backdrop_opacity_pct: 90,
                thumbnail_jpeg: None,
                hdv_tiles: None,
            })
        })
        .collect();
    Ok((derived, true))
}

/// Complete next-generation fixed-layout KFX writer supporting ALL 9 comic/manga/webtoon
/// features plus Switchable Dual Reading Orders (`$701`/`$702`) for fixed-layout EPUBs.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn write_comic_kfx_with_options<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    options: &ComicKfxOptions,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    write_comic_kfx_with_options_cancellable(
        pages, output, title, author, direction, identity, asin, options, None, None, None,
        progress,
    )
}

/// Cancellable comic KFX writer that reuses Stage 1 precomputed thumbnails / Guided View panels /
/// HDV tiles and shares a single `MediaSpool` across Stage 1 and Stage 2.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_comic_kfx_with_options_cancellable<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    options: &ComicKfxOptions,
    precomputed: Option<&mut [PrecomputedPageAssets]>,
    shared_spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    check_cancelled(cancel)?;
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }
    let rtl = direction == "rtl";
    let total_pages = pages.len();

    // Multi-core bounded-RAM preprocessing pass: Guided View panels, spooled HDV tiles, and thumbnails.
    // Reuses `shared_spool` when supplied (eliminating the second 64 MiB RAM spool) and skips the
    // worker pool completely when Stage 1 already precomputed all requested derived assets.
    let local_spool: Option<Mutex<MediaSpool>> = shared_spool
        .is_none()
        .then(|| Mutex::new(MediaSpool::new(output.with_extension("derived.spool"))));
    let active_spool = shared_spool.or(local_spool.as_ref()).unwrap();
    let (mut derived, ran_stage2) = derive_page_assets_parallel(
        pages,
        options,
        rtl,
        precomputed,
        active_spool,
        cancel,
        &mut progress,
    )?;
    if (ran_stage2 || shared_spool.is_some())
        && let Ok(mut guard) = active_spool.lock()
    {
        guard.flush()?;
    }
    check_cancelled(cancel)?;

    let id_uuid = Uuid::parse_str(identity).context("Invalid comic book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, if options.is_magazine { "MAGZ" } else { "EBOK" }),
        None => (
            synthetic_id,
            if options.is_magazine { "MAGZ" } else { "PDOC" },
        ),
    };
    let container_id = make_container_id(&format!("comic:{identity}"));

    let plans = build_section_plans(pages, &options.page_annotations, options.facing_pages, rtl);
    let has_facing_spread = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::FacingPair { .. }));
    let has_dps = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::Single { is_dps: true, .. }));
    let has_text_popups = options
        .page_annotations
        .iter()
        .take(total_pages)
        .any(|a| a.popups.iter().any(|p| !p.text.trim().is_empty()));
    // Per Amazon `com.amazon.adapter.common.m.i` & `com.amazon.adapter.common.n.a.t`,
    // `TEXT_POPUP_EXPERIENCE` (`yj_has_text_popups`) and `GUIDED_VIEW_EXPERIENCE`
    // (`yj_publisher_panels`) are strictly mutually exclusive: any fixed-layout book with
    // text popups runs in `TEXT_POPUP_EXPERIENCE`, whereas pure comics run in Guided View.
    let has_guided_view_panels = !has_text_popups && derived.iter().any(|d| !d.panels.is_empty());
    let has_hdv_tiles = derived.iter().any(|d| d.hdv_tiles.is_some());
    let has_hdv_overlapped_tiles = derived
        .iter()
        .any(|d| d.hdv_tiles.as_ref().is_some_and(|t| t.padding > 0));
    let has_thumbnails = derived.iter().any(|d| d.thumbnail_jpeg.is_some());
    // Dual reading orders (`$351` reflow + `$701` fixed + `$702` switch map) are only valid for
    // Kindle Magazines (`MAGZ` + `periodicals_generation_V2`); regular `PDOC`/`EBOK` books must
    // emit a single `$351 default` reading order containing the illustrated fixed-layout plates.
    let has_dual_reading_order = options.is_magazine
        && cde_content_type == "MAGZ"
        && options.page_annotations.iter().take(total_pages).any(|a| {
            a.reflow_text
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
        });

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let has_chapters = pages.iter().any(|p| p.chapter.is_some());
    let toc_nav_id = has_chapters.then(|| symtab.intern("nav_toc"));
    let thumbs_nav_id = has_thumbnails.then(|| symtab.intern("nav_thumbnails"));
    let scrubbers_nav_id = has_thumbnails.then(|| symtab.intern("nav_scrubbers"));

    // Allocate symbols for each page resource:
    // - `e{i}` + `resource/rsrc{i}` are ALWAYS present (monolithic image OR SD fallback for HDV pages).
    // - `e{i}-hd` is interned for HDV-tiled pages and referenced via `$635 yj.variants` on `e{i}`.
    let resource_ids: Vec<u32> = (0..total_pages)
        .map(|i| symtab.intern(&format!("e{i}")))
        .collect();
    let raw_ids: Vec<u32> = (0..total_pages)
        .map(|i| symtab.intern(&format!("resource/rsrc{i}")))
        .collect();
    let hdv_res_ids: Vec<Option<u32>> = (0..total_pages)
        .map(|i| {
            derived[i]
                .hdv_tiles
                .as_ref()
                .map(|_| symtab.intern(&format!("e{i}-hd")))
        })
        .collect();
    let thumb_res_ids: Vec<Option<u32>> = (0..total_pages)
        .map(|i| {
            derived[i]
                .thumbnail_jpeg
                .as_ref()
                .map(|_| symtab.intern(&format!("e{i}_thumb")))
        })
        .collect();
    let thumb_raw_ids: Vec<Option<u32>> = (0..total_pages)
        .map(|i| {
            derived[i]
                .thumbnail_jpeg
                .as_ref()
                .map(|_| symtab.intern(&format!("resource/rsrc{i}_thumb.jpg")))
        })
        .collect();

    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut fixed_section_sids: Vec<u32> = Vec::with_capacity(plans.len());
    let mut reflow_section_sids: Vec<u32> = Vec::new();
    let mut switch_mappings: Vec<SwitchMapping> = Vec::new();
    let mut fixed_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::with_capacity(plans.len());
    let mut reflow_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::new();
    let mut reflow_locations: Vec<IonValue> = Vec::new();
    let mut fixed_locations: Vec<IonValue> = Vec::with_capacity(total_pages);
    let mut page_list_targets: Vec<i64> = Vec::with_capacity(total_pages);
    let mut reflow_first_eids: Vec<(usize, i64)> = Vec::new();
    let mut contains: Vec<IonValue> = Vec::with_capacity(total_pages * 6);
    let mut dependencies: Vec<IonValue> = Vec::with_capacity(total_pages * 4);
    let mut page_first_eids: Vec<i64> = vec![1000; total_pages];
    let mut section_first_eids: Vec<(usize, i64)> = Vec::with_capacity(plans.len());
    let mut popup_strings: Vec<String> = Vec::new();
    let mut gv_style_map: FxHashMap<GvStyleKey, u32> = FxHashMap::default();
    let mut backdrop_style_map: FxHashMap<(u32, u8), u32> = FxHashMap::default();
    let mut popup_card_resources: FxHashMap<(usize, usize), (u32, u32, u32)> = FxHashMap::default();
    let mut has_jpeg_rst_marker = false;
    let popup_content_sid = has_dual_reading_order.then(|| symtab.intern("content_1"));

    let reflow_text_style_sid = if has_dual_reading_order {
        let sid = symtab.intern("s_reflow_text");
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (173, IonValue::Symbol(sid)),
                (
                    16,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_int(1)),
                        (306, IonValue::Symbol(505)),
                    ]),
                ),
                (
                    42,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_from_f64(1.2)),
                        (306, IonValue::Symbol(310)),
                    ]),
                ),
            ])),
        });
        contains.push(IonValue::Symbol(sid));
        Some(sid)
    } else {
        None
    };

    let mut next_eid: i64 = 1000;
    let mut alloc_eid = || {
        let e = next_eid;
        next_eid += 1;
        e
    };

    // Distribute Stage 2 progress smoothly across packing, popup cards, layouts, and disk streaming.
    let (pack_start, pack_span, popup_start, popup_span, layout_start, layout_span, stream_start) =
        if ran_stage2 {
            (
                0.38f32, 0.24f32, 0.62f32, 0.06f32, 0.68f32, 0.10f32, 0.78f32,
            )
        } else {
            (
                0.02f32, 0.48f32, 0.50f32, 0.08f32, 0.58f32, 0.18f32, 0.76f32,
            )
        };

    // When `has_text_popups` is active (`PopupPanelReadingViewController`), pre-crop each image
    // panel (`e_panel_{n}`) BEFORE `pages[index].blob` is moved into `$417` raw media so every
    // `$439` image panel target renders with `(0, 0)` inner offsets (dead-centered & unclipped).
    let mut panel_card_resources: FxHashMap<(usize, usize), (u32, u32, u32)> = FxHashMap::default();
    if has_text_popups {
        let mut panel_res_counter: usize = 0;
        let mut cached_spool_file: Option<(std::path::PathBuf, std::fs::File)> = None;
        for (page_idx, d) in derived.iter().enumerate() {
            if d.panels.is_empty() {
                continue;
            }
            let Ok(raw_bytes) = pages[page_idx]
                .blob
                .read_cow_with_cache(&mut cached_spool_file)
            else {
                continue;
            };
            let Ok(decoded) = image::load_from_memory(&raw_bytes) else {
                continue;
            };
            let rgb = decoded.into_rgb8();
            for (panel_idx, panel) in d.panels.iter().enumerate() {
                if let Some((card_jpg, card_w, card_h)) = crop_panel_popup_jpeg(&rgb, panel.rect) {
                    let p_res_sid = symtab.intern(&format!("e_panel_{panel_res_counter}"));
                    let p_loc = format!("resource/rsrc_panel_{panel_res_counter}.jpg");
                    let p_raw_sid = symtab.intern(&p_loc);
                    panel_res_counter += 1;
                    entities.push(KfxEntity {
                        ftype: 164,
                        fid: Some(p_res_sid),
                        payload: EntityPayload::Ion(IonValue::Struct(vec![
                            (161, IonValue::Symbol(285)),
                            (162, IonValue::String("image/jpg".into())),
                            (165, IonValue::String(p_loc)),
                            (422, IonValue::dec_int(card_w as i128)),
                            (423, IonValue::dec_int(card_h as i128)),
                            (175, IonValue::Symbol(p_res_sid)),
                        ])),
                    });
                    entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(p_raw_sid),
                        payload: EntityPayload::RawBlob(MediaBlob::Memory(card_jpg)),
                    });
                    contains.push(IonValue::Symbol(p_res_sid));
                    contains.push(IonValue::Symbol(p_raw_sid));
                    dependencies.push(IonValue::Struct(vec![
                        (155, IonValue::Symbol(p_res_sid)),
                        (254, IonValue::List(vec![IonValue::Symbol(p_raw_sid)])),
                    ]));
                    panel_card_resources.insert((page_idx, panel_idx), (p_res_sid, card_w, card_h));
                }
            }
        }
    }

    // Emit each page's $164 external_resource (+ optional HDV $635 variant w/ 512x512 tiles + optional $214 thumbnail)
    let mut pack_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (index, page) in pages.iter_mut().enumerate() {
        check_cancelled(cancel)?;
        let w = page.width as i128;
        let h = page.height as i128;
        let resource = resource_ids[index];
        let raw_id = raw_ids[index];
        let format_sid = if page.format == "png" { 284 } else { 285 };
        let mime_str = if page.format == "png" {
            "image/png"
        } else {
            "image/jpg"
        };

        // Optional thumbnail resource ($214: $164:: thumb_res_sid).
        // Per Amazon's KFX entity_dependencies ($419) spec, a $164 resource ONLY lists
        // $417 raw_media in its own $254 dependencies; the parent $260 section lists both
        // the primary $164 resource and its $214 thumbnail $164 resource.
        let mut thumb_res_ref: Option<IonValue> = None;
        if let (Some((thumb_blob, tw, th)), Some(t_res), Some(t_raw)) = (
            derived[index].thumbnail_jpeg.take(),
            thumb_res_ids[index],
            thumb_raw_ids[index],
        ) {
            let t_loc = format!("resource/rsrc{index}_thumb.jpg");
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(t_res),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(t_loc)),
                    (422, IonValue::dec_int(tw as i128)),
                    (423, IonValue::dec_int(th as i128)),
                    (175, IonValue::Symbol(t_res)),
                ])),
            });
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(t_raw),
                payload: EntityPayload::RawBlob(thumb_blob),
            });
            contains.push(IonValue::Symbol(t_res));
            contains.push(IonValue::Symbol(t_raw));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(t_res)),
                (254, IonValue::List(vec![IonValue::Symbol(t_raw)])),
            ]));
            thumb_res_ref = Some(IonValue::Annotated(
                vec![164],
                Box::new(IonValue::Symbol(t_res)),
            ));
        }

        let mut res_fields: Vec<(u32, IonValue)>;
        let mut res_deps = Vec::new();

        // HDV Tiled Image: Amazon `KindleImageProcessor` schema keeps a mandatory SD fallback
        // (`<= 1920px` JPEG) on the primary `$164` (`eN` -> `$165: "resource/rsrcN"`), and attaches
        // the full-resolution 512x512 tiled grid as a separate `$164` (`eN-hd`) via `$635 yj.variants`.
        if let Some(tiled) = derived[index].hdv_tiles.take() {
            let (sd_blob, sd_w, sd_h) = tiled.sd_fallback;
            let hd_res =
                hdv_res_ids[index].expect("HDV tiled page must have interned variant $164 symbol");
            let sd_loc = format!("resource/rsrc{index}");

            if !has_jpeg_rst_marker
                && matches!(
                    sd_blob,
                    MediaBlob::Memory(ref bytes)
                        if crate::engine::images::jpeg_scan_has_restart_marker(bytes)
                )
            {
                has_jpeg_rst_marker = true;
            }
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_id),
                payload: EntityPayload::RawBlob(sd_blob),
            });
            contains.push(IonValue::Symbol(raw_id));
            res_deps.push(IonValue::Symbol(raw_id));

            res_fields = vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (165, IonValue::String(sd_loc)),
                (422, IonValue::dec_int(sd_w as i128)),
                (423, IonValue::dec_int(sd_h as i128)),
                (175, IonValue::Symbol(resource)),
            ];
            if let Some(t_ref) = thumb_res_ref {
                res_fields.push((214, t_ref));
            }
            res_fields.push((635, IonValue::List(vec![IonValue::Symbol(hd_res)])));

            let mut tile_rows_ion = Vec::with_capacity(tiled.rows.len());
            let mut hd_tile_deps = Vec::new();
            for (ty, row) in tiled.rows.into_iter().enumerate() {
                let mut row_ion = Vec::with_capacity(row.len());
                for (tx, tile_blob) in row.into_iter().enumerate() {
                    let loc = format!("resource/rsrc{index}-hd-tile-{tx}-{ty}");
                    let tile_sid = symtab.intern(&loc);
                    entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(tile_sid),
                        payload: EntityPayload::RawBlob(tile_blob),
                    });
                    contains.push(IonValue::Symbol(tile_sid));
                    hd_tile_deps.push(IonValue::Symbol(tile_sid));
                    row_ion.push(IonValue::String(loc));
                }
                tile_rows_ion.push(IonValue::List(row_ion));
            }
            let mut hd_fields = vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(hd_res)),
                (637, IonValue::Int(tiled.tile_w as i128)),
                (638, IonValue::Int(tiled.tile_h as i128)),
            ];
            if tiled.padding > 0 {
                hd_fields.push((797, IonValue::Int(tiled.padding as i128)));
            }
            hd_fields.push((636, IonValue::List(tile_rows_ion)));
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(hd_res),
                payload: EntityPayload::Ion(IonValue::Struct(hd_fields)),
            });
            contains.push(IonValue::Symbol(hd_res));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(hd_res)),
                (254, IonValue::List(hd_tile_deps)),
            ]));

            // Drop original page blob now that SD fallback + HD tiles are stored
            let _ = std::mem::take(&mut page.blob);
        } else {
            res_fields = vec![
                (161, IonValue::Symbol(format_sid)),
                (162, IonValue::String(mime_str.into())),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(resource)),
            ];
            if let Some(t_ref) = thumb_res_ref {
                res_fields.push((214, t_ref));
            }
            res_fields.push((165, IonValue::String(format!("resource/rsrc{index}"))));
            let image_blob = std::mem::take(&mut page.blob);
            if image_blob.is_empty() {
                bail!("A prepared page had no image data.");
            }
            if !has_jpeg_rst_marker
                && format_sid == 285
                && (page.has_rst_marker
                    || matches!(
                        image_blob,
                        MediaBlob::Memory(ref bytes)
                            if crate::engine::images::jpeg_scan_has_restart_marker(bytes)
                    ))
            {
                has_jpeg_rst_marker = true;
            }
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_id),
                payload: EntityPayload::RawBlob(image_blob),
            });
            contains.push(IonValue::Symbol(raw_id));
            res_deps.push(IonValue::Symbol(raw_id));
        }

        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(res_fields)),
        });
        contains.push(IonValue::Symbol(resource));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(resource)),
            (254, IonValue::List(res_deps)),
        ]));

        let done = index + 1;
        if pack_throttler.should_emit(done, total_pages) {
            progress(
                &format!("Building the comic · packing page {done} of {total_pages}"),
                pack_start + pack_span * (done as f32 / total_pages as f32),
            );
        }
    }

    // Optional dedicated custom cover image resource (`e_cover`) when the user provided a custom cover
    let cover_image_name = if let Some(ref cov_bytes) = options.custom_cover_jpeg
        && !cov_bytes.is_empty()
        && let Some((cw, ch)) = image::ImageReader::new(std::io::Cursor::new(cov_bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
        && cw > 0
        && ch > 0
    {
        let cov_res_sid = symtab.intern("e_cover");
        let cov_loc = "resource/rsrc_cover.jpg";
        let cov_raw_sid = symtab.intern(cov_loc);
        if !has_jpeg_rst_marker && crate::engine::images::jpeg_scan_has_restart_marker(cov_bytes) {
            has_jpeg_rst_marker = true;
        }
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(cov_res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(285)),
                (162, IonValue::String("image/jpg".into())),
                (165, IonValue::String(cov_loc.into())),
                (422, IonValue::dec_int(cw as i128)),
                (423, IonValue::dec_int(ch as i128)),
                (175, IonValue::Symbol(cov_res_sid)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(cov_raw_sid),
            payload: EntityPayload::RawBlob(MediaBlob::Memory(cov_bytes.clone())),
        });
        contains.push(IonValue::Symbol(cov_res_sid));
        contains.push(IonValue::Symbol(cov_raw_sid));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(cov_res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(cov_raw_sid)])),
        ]));
        "e_cover"
    } else {
        "e0"
    };

    // Pre-render each `ComicTextPopup` in parallel into crisp 2x-supersampled editorial STIX Two
    // serif JPEG cards (`e_popup_{n}` -> `$164`/`$417`) in exact deterministic `(page_idx, popup_idx)` order
    // (matching Amazon `TargetPanelPopupTransformer` + KRF4 `OrdinalPageStateSet::parseRegion`).
    let popup_tasks: Vec<(usize, usize, &ComicTextPopup)> = options
        .page_annotations
        .iter()
        .take(total_pages)
        .enumerate()
        .flat_map(|(page_idx, ann)| {
            ann.popups
                .iter()
                .enumerate()
                .map(move |(popup_idx, popup)| (page_idx, popup_idx, popup))
        })
        .collect();
    let rendered_popups: Vec<Option<(Vec<u8>, u32, u32)>> = if popup_tasks.is_empty() {
        Vec::new()
    } else if popup_tasks.len() == 1 {
        progress(
            "Building the comic · rendering popup card (1 of 1)",
            popup_start,
        );
        let out = vec![render_popup_card_jpeg(popup_tasks[0].2)];
        progress(
            "Building the comic · rendering popup card (1 of 1)",
            popup_start + popup_span,
        );
        out
    } else {
        let popup_total = popup_tasks.len();
        progress(
            &format!("Building the comic · rendering popup cards (1 of {popup_total})"),
            popup_start,
        );
        let popup_workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2)
            .clamp(1, 16)
            .min(popup_total);
        type PopupSlot = Mutex<Option<Option<(Vec<u8>, u32, u32)>>>;
        let next_task = AtomicUsize::new(0);
        let popup_progress =
            crate::engine::progress::ParallelProgress::new(popup_total, popup_workers);
        let task_slots: Vec<PopupSlot> = (0..popup_total).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            let tasks_ref = &popup_tasks;
            let next_ref = &next_task;
            let prog_ref = &popup_progress;
            let slots_ref = &task_slots;
            for _ in 0..popup_workers {
                scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let ti = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if ti >= tasks_ref.len() {
                            break;
                        }
                        let rendered = render_popup_card_jpeg(tasks_ref[ti].2);
                        if let Ok(mut g) = slots_ref[ti].lock() {
                            *g = Some(rendered);
                        }
                        prog_ref.inc();
                    }
                });
            }
            popup_progress.wait_and_report(
                cancel,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    progress(
                        &format!("Building the comic · rendering popup cards ({done} of {tot})"),
                        popup_start + popup_span * (done as f32 / tot as f32),
                    );
                },
            );
        });
        task_slots
            .into_iter()
            .map(|m| m.into_inner().ok().flatten().flatten())
            .collect()
    };

    let mut popup_res_counter: usize = 0;
    for ((page_idx, popup_idx, _), rendered) in popup_tasks.into_iter().zip(rendered_popups) {
        if let Some((card_jpg, card_w, card_h)) = rendered {
            let p_res_sid = symtab.intern(&format!("e_popup_{popup_res_counter}"));
            let p_loc = format!("resource/rsrc_popup_{popup_res_counter}.jpg");
            let p_raw_sid = symtab.intern(&p_loc);
            popup_res_counter += 1;
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(p_res_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(p_loc)),
                    (422, IonValue::dec_int(card_w as i128)),
                    (423, IonValue::dec_int(card_h as i128)),
                    (175, IonValue::Symbol(p_res_sid)),
                ])),
            });
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(p_raw_sid),
                payload: EntityPayload::RawBlob(MediaBlob::Memory(card_jpg)),
            });
            contains.push(IonValue::Symbol(p_res_sid));
            contains.push(IonValue::Symbol(p_raw_sid));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(p_res_sid)),
                (254, IonValue::List(vec![IonValue::Symbol(p_raw_sid)])),
            ]));
            popup_card_resources.insert((page_idx, popup_idx), (p_res_sid, card_w, card_h));
        }
    }

    // Helper to build a dimensioned pixel struct (`{ $307: v, $306: $319 px }`) matching Amazon
    // `com.amazon.adapter.common.n.a.s` & `com.amazon.adapter.common.l.a.V` (`UNIT_PIXEL`).
    let px = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(319)),
        ])
    };

    // Helper to intern deduplicated Amazon Guided View & Text Popup `$157` style fragments (`s_gv_N`)
    // so positioning, clipping, and box fill properties live on top-level `$157` styles rather
    // than inline on storyline nodes.
    let intern_gv_style = |key: GvStyleKey,
                           symtab: &mut SymbolTable,
                           entities: &mut Vec<KfxEntity>,
                           contains: &mut Vec<IonValue>,
                           gv_style_map: &mut FxHashMap<GvStyleKey, u32>|
     -> u32 {
        if let Some(&sid) = gv_style_map.get(&key) {
            return sid;
        }
        let idx = gv_style_map.len();
        let sid = symtab.intern(&format!("s_gv_{idx}"));
        let mut style_fields = vec![(173, IonValue::Symbol(sid)), (183, IonValue::Symbol(324))];
        if key.clip {
            style_fields.push((476, IonValue::Bool(true)));
        }
        style_fields.push((58, px(key.top as i128)));
        style_fields.push((59, px(key.left as i128)));
        style_fields.push((56, px(key.width as i128)));
        style_fields.push((57, px(key.height as i128)));
        if let Some((fill_color, opacity_pct)) = key.fill {
            style_fields.push((70, IonValue::Int(fill_color as i128)));
            let opacity_val = if opacity_pct == 100 {
                IonValue::dec_int(1)
            } else {
                IonValue::dec_from_f64((opacity_pct as f64) / 100.0)
            };
            style_fields.push((72, opacity_val));
        }
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(style_fields)),
        });
        contains.push(IonValue::Symbol(sid));
        gv_style_map.insert(key, sid);
        sid
    };

    // Helper to intern a deduplicated top-level `$157` style fragment for Guided View / popup `$429 backdrop_style`.
    // Matches Amazon `com.amazon.adapter.common.n.a.s.a(b, String)`: opaque ARGB in `$70 fill_color`
    // and separate fractional opacity in `$72 fill_opacity`.
    let intern_backdrop_style = |bg_argb: u32,
                                 opacity_pct: u8,
                                 symtab: &mut SymbolTable,
                                 entities: &mut Vec<KfxEntity>,
                                 contains: &mut Vec<IonValue>,
                                 backdrop_style_map: &mut FxHashMap<(u32, u8), u32>|
     -> u32 {
        let opaque_bg = bg_argb | 0xFF00_0000;
        let key = (opaque_bg, opacity_pct);
        if let Some(&sid) = backdrop_style_map.get(&key) {
            return sid;
        }
        let idx = backdrop_style_map.len();
        let sid = symtab.intern(&format!("s_backdrop_{idx}"));
        // Kindle `libYJR` treats `fill_opacity <= 0.0` as unset and falls back to its default 0.70
        // dimming mask; use `0.001` (`> 0.0`, rounds to alpha 0) when transparent (`opacity_pct == 0`).
        let opacity_f = if opacity_pct == 0 {
            0.001
        } else {
            (opacity_pct as f64) / 100.0
        };
        let style_fields = vec![
            (173, IonValue::Symbol(sid)),
            (70, IonValue::Int(opaque_bg as i128)),
            (72, IonValue::dec_from_f64(opacity_f)),
        ];
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(style_fields)),
        });
        contains.push(IonValue::Symbol(sid));
        backdrop_style_map.insert(key, sid);
        sid
    };

    // Optional Switchable Dual Reading Order ($701/$702) reflowable text sections.
    // Emitted BEFORE fixed sections so EIDs and PIDs are strictly monotonically ascending across
    // `$169`, `$264`, `$265`, and `$550` (reflow `$351` comes first, fixed `$701` comes second).
    if has_dual_reading_order
        && let (Some(c_sid), Some(st_sid)) = (popup_content_sid, reflow_text_style_sid)
    {
        for (page_idx, ann) in options
            .page_annotations
            .iter()
            .take(total_pages)
            .enumerate()
        {
            let Some(ref text) = ann.reflow_text else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let r_sec_sid = symtab.intern(&format!("cr{page_idx}"));
            let r_story_sid = symtab.intern(&format!("lr{page_idx}"));
            let tpl_eid = alloc_eid();
            let txt_eid = alloc_eid();
            let str_idx = popup_strings.len() as i128;
            popup_strings.push(trimmed.to_owned());

            entities.push(KfxEntity {
                ftype: 260,
                fid: Some(r_sec_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (174, IonValue::Symbol(r_sec_sid)),
                    (
                        141,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(tpl_eid as i128)),
                            (176, IonValue::Symbol(r_story_sid)),
                            (159, IonValue::Symbol(269)),
                        ])]),
                    ),
                ])),
            });
            entities.push(KfxEntity {
                ftype: 259,
                fid: Some(r_story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(r_story_sid)),
                    (
                        146,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(txt_eid as i128)),
                            (157, IonValue::Symbol(st_sid)),
                            (159, IonValue::Symbol(269)),
                            (
                                145,
                                IonValue::Struct(vec![
                                    (SID_NAME, IonValue::Symbol(c_sid)),
                                    (403, IonValue::Int(str_idx)),
                                ]),
                            ),
                        ])]),
                    ),
                ])),
            });
            reflow_section_sids.push(r_sec_sid);
            contains.push(IonValue::Symbol(r_sec_sid));
            contains.push(IonValue::Symbol(r_story_sid));

            let char_count = trimmed.chars().count().max(1) as i64;
            reflow_section_records.push((r_sec_sid, vec![(tpl_eid, 1), (txt_eid, char_count)]));
            reflow_locations.push(IonValue::Struct(vec![
                (155, IonValue::Int(tpl_eid as i128)),
                (143, IonValue::Int(0)),
            ]));
            reflow_first_eids.push((page_idx, tpl_eid));
        }
    }

    // Build $260 sections & $259 storylines according to SectionPlan:
    // - `Single { is_dps: false }`: exact Amazon/Death-Note single page (`$156: $326 scale_fit`, `$140: $320 center`).
    // - `Single { is_dps: true }`: Amazon Connected Page Spread (`$156: $323 vertical`, `$656: true`, `$655: 2`,
    //    no `$66`/`$67`/`$140` on PT, 1 `$156: $326 scale_fit` child in storyline).
    // - `FacingPair { first_idx, second_idx }`: Amazon Facing Page (`$156: $438 facing_page`, no `$66`/`$67`/`$140`
    //    on PT, EXACTLY TWO `$156: $326 scale_fit` children in storyline, both child EIDs in `$550` locations).
    let total_plans = plans.len().max(1);
    let mut layout_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (sec_idx, plan) in plans.iter().enumerate() {
        let sec_sid = symtab.intern(&format!("c{sec_idx}"));
        let story_sid = symtab.intern(&format!("l{sec_idx}"));
        fixed_section_sids.push(sec_sid);

        let mut sec_eid_lens: Vec<(i64, i64)> = Vec::new();
        let mut sec_res_deps: Vec<IonValue> = Vec::new();
        let mut sec_opt_deps: Vec<IonValue> = Vec::new();
        let mut page_templates: Vec<IonValue> = Vec::new();
        let mut story_items: Vec<IonValue> = Vec::new();

        // Build one page's content nodes (base image box + Guided View or Text Popup activations/targets)
        // placed directly inside the page's `scale_fit` container (or `$259` storyline when PT is `scale_fit`).
        let build_page_nodes = |page_idx: usize,
                                alloc_eid: &mut dyn FnMut() -> i64,
                                sec_eid_lens: &mut Vec<(i64, i64)>,
                                sec_res_deps: &mut Vec<IonValue>,
                                sec_opt_deps: &mut Vec<IonValue>,
                                symtab: &mut SymbolTable,
                                entities: &mut Vec<KfxEntity>,
                                contains: &mut Vec<IonValue>,
                                gv_style_map: &mut FxHashMap<GvStyleKey, u32>,
                                backdrop_style_map: &mut FxHashMap<(u32, u8), u32>|
         -> Vec<IonValue> {
            #[derive(Clone, Copy)]
            enum PageActivationKind<'a> {
                Panel(&'a DetectedPanel),
                Popup {
                    popup: &'a ComicTextPopup,
                    card_res_sid: u32,
                    card_w: u32,
                    card_h: u32,
                },
            }
            struct PageActivation<'a> {
                ordinal: u32,
                kind_rank: u8,
                orig_idx: usize,
                kind: PageActivationKind<'a>,
            }

            let w = pages[page_idx].width as i128;
            let h = pages[page_idx].height as i128;
            let resource = resource_ids[page_idx];
            sec_res_deps.push(IonValue::Symbol(resource));
            if let Some(t_res) = thumb_res_ids[page_idx] {
                sec_res_deps.push(IonValue::Symbol(t_res));
            }
            if let Some(hd_res) = hdv_res_ids[page_idx] {
                sec_opt_deps.push(IonValue::Symbol(hd_res));
            }

            let box_eid = alloc_eid();
            let img_eid = alloc_eid();
            sec_eid_lens.push((box_eid, 1));
            sec_eid_lens.push((img_eid, 1));

            let mut nodes = vec![IonValue::Struct(vec![
                (155, IonValue::Int(box_eid as i128)),
                (56, IonValue::Int(w)),
                (57, IonValue::Int(h)),
                (546, IonValue::Symbol(377)),
                (156, IonValue::Symbol(323)),
                (159, IonValue::Symbol(270)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(img_eid as i128)),
                        (56, IonValue::Int(w)),
                        (57, IonValue::Int(h)),
                        (175, IonValue::Symbol(resource)),
                        (546, IonValue::Symbol(377)),
                        (159, IonValue::Symbol(271)),
                        (183, IonValue::Symbol(324)),
                    ])]),
                ),
            ])];

            // Merge-sort all panel and rasterized text-popup activations by ordinal, emit ALL
            // activation `$270` boxes first, then ALL full-page 3-level `$439 zoom_target`
            // containers (`$439 -> [$270 backdrop ($429), $270 clip ($476: true) -> $271($175)]`),
            // allocating EIDs in exact `$146` tree traversal order so `$264` and `$265` stay
            // strictly ascending. Both `GUIDED_VIEW_EXPERIENCE` and `TEXT_POPUP_EXPERIENCE`
            // require this 3-level `$439` tree in KRF4's `OrdinalPageStateSet::parseRegion`.
            let page_panels = &derived[page_idx].panels;
            let page_popups: &[ComicTextPopup] = options
                .page_annotations
                .get(page_idx)
                .map(|a| a.popups.as_slice())
                .unwrap_or(&[]);

            let mut activations: Vec<PageActivation<'_>> =
                Vec::with_capacity(page_panels.len() + page_popups.len());
            for (orig_idx, panel) in page_panels.iter().enumerate() {
                activations.push(PageActivation {
                    ordinal: panel.ordinal,
                    kind_rank: 0,
                    orig_idx,
                    kind: PageActivationKind::Panel(panel),
                });
            }
            for (orig_idx, popup) in page_popups.iter().enumerate() {
                if let Some(&(card_res_sid, card_w, card_h)) =
                    popup_card_resources.get(&(page_idx, orig_idx))
                {
                    activations.push(PageActivation {
                        ordinal: popup.ordinal,
                        kind_rank: 1,
                        orig_idx,
                        kind: PageActivationKind::Popup {
                            popup,
                            card_res_sid,
                            card_w,
                            card_h,
                        },
                    });
                }
            }

            if activations.is_empty() {
                return nodes;
            }

            activations.sort_by_key(|a| (a.ordinal, a.kind_rank, a.orig_idx));
            let needs_renumber = activations.first().is_some_and(|a| a.ordinal == 0)
                || activations.windows(2).any(|w| w[0].ordinal == w[1].ordinal);
            if needs_renumber {
                for (idx, act) in activations.iter_mut().enumerate() {
                    act.ordinal = (idx + 1) as u32;
                }
            }

            // Pass 1: allocate all activation box EIDs first (matching `$146` child order).
            let act_eids: Vec<i64> = (0..activations.len())
                .map(|_| {
                    let eid = alloc_eid();
                    sec_eid_lens.push((eid, 1));
                    eid
                })
                .collect();

            // Pass 2: build all full-page 3-level `$439 zoom_target` nodes and allocate their
            // EIDs sequentially in exact `$146` traversal order.
            // In `TEXT_POPUP_EXPERIENCE` (`PopupPanelReadingViewController`), `KPPMainAppV2`'s
            // `YJPageInflater::inflatePanelsToViews` derives the `PopupPanelView` backdrop frame
            // strictly from `$439.children[0]` in unscaled 1:1 page pixels (painting an unscaled
            // dark-gray scrim rectangle in the top-left of the viewport), while `visitContentDFS`
            // renders all `$439` children with the full page-to-screen scale transform. Placing a
            // zero-sized (`0x0`) leading placeholder container as `children[0]` collapses that
            // unscaled scrim to 0×0 pixels so centered framed popup & image panel cards render
            // cleanly with zero gray overlay artifacts. Pure comic `GUIDED_VIEW_EXPERIENCE` keeps
            // the full-page opaque backdrop & `$429` dimming style.
            let bg_style_sid = if has_text_popups {
                None
            } else {
                Some(intern_backdrop_style(
                    derived[page_idx].backdrop_argb,
                    derived[page_idx].backdrop_opacity_pct,
                    symtab,
                    entities,
                    contains,
                    backdrop_style_map,
                ))
            };
            let target_style_sid = intern_gv_style(
                GvStyleKey {
                    top: 0,
                    left: 0,
                    width: w as i64,
                    height: h as i64,
                    clip: false,
                    fill: None,
                },
                symtab,
                entities,
                contains,
                gv_style_map,
            );
            let backdrop_frame_style_sid = intern_gv_style(
                GvStyleKey {
                    top: 0,
                    left: 0,
                    width: if has_text_popups { 0 } else { w as i64 },
                    height: if has_text_popups { 0 } else { h as i64 },
                    clip: false,
                    fill: if has_text_popups {
                        None
                    } else {
                        Some((0, 100))
                    },
                },
                symtab,
                entities,
                contains,
                gv_style_map,
            );

            let mut target_eids: Vec<i64> = Vec::with_capacity(activations.len());
            let mut target_nodes: Vec<IonValue> = Vec::with_capacity(activations.len());

            for act in &activations {
                let target_eid = alloc_eid();
                target_eids.push(target_eid);
                sec_eid_lens.push((target_eid, 1));
                let backdrop_eid = alloc_eid();
                sec_eid_lens.push((backdrop_eid, 1));
                let mut backdrop_fields = vec![
                    (155, IonValue::Int(backdrop_eid as i128)),
                    (159, IonValue::Symbol(270)),
                    (157, IonValue::Symbol(backdrop_frame_style_sid)),
                ];
                if let Some(bg_sid) = bg_style_sid {
                    backdrop_fields.push((
                        429,
                        IonValue::Annotated(vec![157], Box::new(IonValue::Symbol(bg_sid))),
                    ));
                }
                let backdrop_child_opt = Some(IonValue::Struct(backdrop_fields));

                match act.kind {
                    PageActivationKind::Panel(panel) => {
                        let clip_eid = alloc_eid();
                        let inner_img_eid = alloc_eid();
                        sec_eid_lens.push((clip_eid, 1));
                        sec_eid_lens.push((inner_img_eid, 1));

                        if let Some(&(card_res_sid, card_w, card_h)) =
                            panel_card_resources.get(&(page_idx, act.orig_idx))
                        {
                            sec_res_deps.push(IonValue::Symbol(card_res_sid));
                            let max_disp_w = ((w as f64) * 0.90).round().clamp(240.0, w as f64);
                            let max_disp_h = ((h as f64) * 0.85).round().clamp(180.0, h as f64);
                            let aspect = (card_w.max(1) as f64) / (card_h.max(1) as f64);
                            let (disp_w_f, disp_h_f) = if max_disp_w / aspect <= max_disp_h {
                                (max_disp_w, max_disp_w / aspect)
                            } else {
                                (max_disp_h * aspect, max_disp_h)
                            };
                            let disp_w = disp_w_f.round().clamp(1.0, w as f64) as i64;
                            let disp_h = disp_h_f.round().clamp(1.0, h as f64) as i64;
                            let clip_left = (w as i64 - disp_w) / 2;
                            let clip_top = (h as i64 - disp_h) / 2;

                            let clip_style_sid = intern_gv_style(
                                GvStyleKey {
                                    top: clip_top,
                                    left: clip_left,
                                    width: disp_w,
                                    height: disp_h,
                                    clip: true,
                                    fill: None,
                                },
                                symtab,
                                entities,
                                contains,
                                gv_style_map,
                            );
                            let card_img_style_sid = intern_gv_style(
                                GvStyleKey {
                                    top: 0,
                                    left: 0,
                                    width: disp_w,
                                    height: disp_h,
                                    clip: false,
                                    fill: None,
                                },
                                symtab,
                                entities,
                                contains,
                                gv_style_map,
                            );
                            let mut children = Vec::with_capacity(2);
                            if let Some(bg_child) = backdrop_child_opt {
                                children.push(bg_child);
                            }
                            children.push(IonValue::Struct(vec![
                                (155, IonValue::Int(clip_eid as i128)),
                                (159, IonValue::Symbol(270)),
                                (157, IonValue::Symbol(clip_style_sid)),
                                (
                                    146,
                                    IonValue::List(vec![IonValue::Struct(vec![
                                        (155, IonValue::Int(inner_img_eid as i128)),
                                        (159, IonValue::Symbol(271)),
                                        (175, IonValue::Symbol(card_res_sid)),
                                        (157, IonValue::Symbol(card_img_style_sid)),
                                    ])]),
                                ),
                            ]));
                            target_nodes.push(IonValue::Struct(vec![
                                (155, IonValue::Int(target_eid as i128)),
                                (159, IonValue::Symbol(439)), // zoom_target
                                (157, IonValue::Symbol(target_style_sid)),
                                (146, IonValue::List(children)),
                            ]));
                        } else {
                            let zoom_x = (w as f64) / (panel.rect.width.max(1) as f64);
                            let zoom_y = (h as f64) / (panel.rect.height.max(1) as f64);
                            let zoom = zoom_x.min(zoom_y).clamp(1.0, 2.5);
                            let zoomed_w =
                                ((panel.rect.width as f64) * zoom).round().min(w as f64) as i64;
                            let zoomed_h =
                                ((panel.rect.height as f64) * zoom).round().min(h as f64) as i64;
                            let clip_left = (w as i64 - zoomed_w) / 2;
                            let clip_top = (h as i64 - zoomed_h) / 2;
                            let scaled_page_w = ((w as f64) * zoom).round() as i64;
                            let scaled_page_h = ((h as f64) * zoom).round() as i64;
                            let crop_left = -(((panel.rect.x as f64) * zoom).round() as i64);
                            let crop_top = -(((panel.rect.y as f64) * zoom).round() as i64);

                            let clip_style_sid = intern_gv_style(
                                GvStyleKey {
                                    top: clip_top,
                                    left: clip_left,
                                    width: zoomed_w,
                                    height: zoomed_h,
                                    clip: true,
                                    fill: None,
                                },
                                symtab,
                                entities,
                                contains,
                                gv_style_map,
                            );
                            let zoomed_img_style_sid = intern_gv_style(
                                GvStyleKey {
                                    top: crop_top,
                                    left: crop_left,
                                    width: scaled_page_w,
                                    height: scaled_page_h,
                                    clip: false,
                                    fill: None,
                                },
                                symtab,
                                entities,
                                contains,
                                gv_style_map,
                            );

                            let mut children = Vec::with_capacity(2);
                            if let Some(bg_child) = backdrop_child_opt {
                                children.push(bg_child);
                            }
                            children.push(IonValue::Struct(vec![
                                (155, IonValue::Int(clip_eid as i128)),
                                (159, IonValue::Symbol(270)),
                                (157, IonValue::Symbol(clip_style_sid)),
                                (
                                    146,
                                    IonValue::List(vec![IonValue::Struct(vec![
                                        (155, IonValue::Int(inner_img_eid as i128)),
                                        (159, IonValue::Symbol(271)),
                                        (175, IonValue::Symbol(resource)),
                                        (157, IonValue::Symbol(zoomed_img_style_sid)),
                                    ])]),
                                ),
                            ]));
                            target_nodes.push(IonValue::Struct(vec![
                                (155, IonValue::Int(target_eid as i128)),
                                (159, IonValue::Symbol(439)), // zoom_target
                                (157, IonValue::Symbol(target_style_sid)),
                                (146, IonValue::List(children)),
                            ]));
                        }
                    }
                    PageActivationKind::Popup {
                        card_res_sid,
                        card_w,
                        card_h,
                        ..
                    } => {
                        // Emit rasterized editorial STIX Two popup card inside `$439 -> [$270 clip -> $271(e_popup_N)]`
                        // (omitting `$429` backdrop child in `TEXT_POPUP_EXPERIENCE` because `PopupPanelPageViewController`
                        // paints `$429` as an unscaled 1:1 pixel box in the top-left corner).
                        sec_res_deps.push(IonValue::Symbol(card_res_sid));
                        let clip_eid = alloc_eid();
                        let card_img_eid = alloc_eid();
                        sec_eid_lens.push((clip_eid, 1));
                        sec_eid_lens.push((card_img_eid, 1));

                        let max_disp_w = ((w as f64) * 0.90).round().clamp(240.0, w as f64);
                        let max_disp_h = ((h as f64) * 0.85).round().clamp(180.0, h as f64);
                        let aspect = (card_w.max(1) as f64) / (card_h.max(1) as f64);
                        let (disp_w_f, disp_h_f) = if max_disp_w / aspect <= max_disp_h {
                            (max_disp_w, max_disp_w / aspect)
                        } else {
                            (max_disp_h * aspect, max_disp_h)
                        };
                        let disp_w = disp_w_f.round().clamp(1.0, w as f64) as i64;
                        let disp_h = disp_h_f.round().clamp(1.0, h as f64) as i64;
                        let clip_left = (w as i64 - disp_w) / 2;
                        let clip_top = (h as i64 - disp_h) / 2;

                        let clip_style_sid = intern_gv_style(
                            GvStyleKey {
                                top: clip_top,
                                left: clip_left,
                                width: disp_w,
                                height: disp_h,
                                clip: true,
                                fill: None,
                            },
                            symtab,
                            entities,
                            contains,
                            gv_style_map,
                        );
                        let card_img_style_sid = intern_gv_style(
                            GvStyleKey {
                                top: 0,
                                left: 0,
                                width: disp_w,
                                height: disp_h,
                                clip: false,
                                fill: None,
                            },
                            symtab,
                            entities,
                            contains,
                            gv_style_map,
                        );

                        let mut children = Vec::with_capacity(2);
                        if let Some(bg_child) = backdrop_child_opt {
                            children.push(bg_child);
                        }
                        children.push(IonValue::Struct(vec![
                            (155, IonValue::Int(clip_eid as i128)),
                            (159, IonValue::Symbol(270)),
                            (157, IonValue::Symbol(clip_style_sid)),
                            (
                                146,
                                IonValue::List(vec![IonValue::Struct(vec![
                                    (155, IonValue::Int(card_img_eid as i128)),
                                    (159, IonValue::Symbol(271)),
                                    (175, IonValue::Symbol(card_res_sid)),
                                    (157, IonValue::Symbol(card_img_style_sid)),
                                ])]),
                            ),
                        ]));
                        target_nodes.push(IonValue::Struct(vec![
                            (155, IonValue::Int(target_eid as i128)),
                            (159, IonValue::Symbol(439)), // zoom_target
                            (157, IonValue::Symbol(target_style_sid)),
                            (146, IonValue::List(children)),
                        ]));
                    }
                }
            }

            // Pass 3: emit all activation `$270` boxes first, followed by all `$439` target nodes.
            for (idx, act) in activations.iter().enumerate() {
                let act_eid = act_eids[idx];
                let target_eid = target_eids[idx];
                let rect = match act.kind {
                    PageActivationKind::Panel(panel) => panel.rect,
                    PageActivationKind::Popup { popup, .. } => popup.source_rect,
                };
                let act_style_sid = intern_gv_style(
                    GvStyleKey {
                        top: rect.y as i64,
                        left: rect.x as i64,
                        width: rect.width as i64,
                        height: rect.height as i64,
                        clip: false,
                        fill: None,
                    },
                    symtab,
                    entities,
                    contains,
                    gv_style_map,
                );
                nodes.push(IonValue::Struct(vec![
                    (155, IonValue::Int(act_eid as i128)),
                    (159, IonValue::Symbol(270)),
                    (427, IonValue::Int(act.ordinal as i128)),
                    (
                        426,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (428, IonValue::Symbol(468)), // zoom_in
                            (474, IonValue::Int(act_eid as i128)),
                            (163, IonValue::Int(target_eid as i128)),
                        ])]),
                    ),
                    (157, IonValue::Symbol(act_style_sid)),
                ]));
            }
            nodes.extend(target_nodes);

            nodes
        };

        let append_template_hints = |fields: &mut Vec<(u32, IonValue)>, use_virtual: bool| {
            if use_virtual {
                fields.push((434, IonValue::Symbol(441)));
            }
            if options.auto_contrast {
                fields.push((668, IonValue::Symbol(441)));
            }
        };
        let page_uses_virtual = |page_idx: usize| -> bool {
            let has_explicit_popups = options
                .page_annotations
                .get(page_idx)
                .is_some_and(|a| !a.popups.is_empty());
            if !derived[page_idx].panels.is_empty() || has_explicit_popups {
                return false;
            }
            options.panel_mode == ComicPanelMode::VirtualPanels
                || options.panel_mode == ComicPanelMode::GuidedView
        };

        match *plan {
            SectionPlan::Single {
                page_idx,
                is_dps: false,
            } => {
                let tpl_eid = alloc_eid();
                section_first_eids.push((page_idx, tpl_eid));
                page_first_eids[page_idx] = tpl_eid;
                sec_eid_lens.push((tpl_eid, 1));
                let w = pages[page_idx].width as i128;
                let h = pages[page_idx].height as i128;

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(326)), // scale_fit
                    (140, IonValue::Symbol(320)), // center
                    (159, IonValue::Symbol(270)),
                ];
                append_template_hints(&mut tpl, page_uses_virtual(page_idx));
                page_templates.push(IonValue::Struct(tpl));

                let nodes = build_page_nodes(
                    page_idx,
                    &mut alloc_eid,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut sec_opt_deps,
                    &mut symtab,
                    &mut entities,
                    &mut contains,
                    &mut gv_style_map,
                    &mut backdrop_style_map,
                );
                story_items.extend(nodes);
                fixed_locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                page_list_targets.push(tpl_eid);
            }
            SectionPlan::Single {
                page_idx,
                is_dps: true,
            } => {
                // Connected Page Spread (`com.amazon.adapter.common.i.a.c` & `kcflocationmap.creator.c`):
                // PT has `layout: vertical ($323)`, `$656: true`, `$655: 2`, NO `$66`/`$67`/`$140`,
                // and storyline has EXACTLY 1 `scale_fit` child container whose EID goes in `$550`.
                let tpl_eid = alloc_eid();
                let page_box_eid = alloc_eid();
                section_first_eids.push((page_idx, page_box_eid));
                page_first_eids[page_idx] = page_box_eid;
                sec_eid_lens.push((tpl_eid, 1));
                sec_eid_lens.push((page_box_eid, 1));
                let w = pages[page_idx].width as i128;
                let h = pages[page_idx].height as i128;

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (156, IonValue::Symbol(323)), // vertical (Amazon Connected Page Spread)
                    (159, IonValue::Symbol(270)),
                    (656, IonValue::Bool(true)), // yj.enable_connected_dps
                    (655, IonValue::Int(2)),     // yj.connected_pagination
                ];
                append_template_hints(&mut tpl, page_uses_virtual(page_idx));
                page_templates.push(IonValue::Struct(tpl));

                let nodes = build_page_nodes(
                    page_idx,
                    &mut alloc_eid,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut sec_opt_deps,
                    &mut symtab,
                    &mut entities,
                    &mut contains,
                    &mut gv_style_map,
                    &mut backdrop_style_map,
                );
                story_items.push(IonValue::Struct(vec![
                    (155, IonValue::Int(page_box_eid as i128)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(326)), // scale_fit
                    (140, IonValue::Symbol(320)), // center
                    (159, IonValue::Symbol(270)),
                    (146, IonValue::List(nodes)),
                ]));
                fixed_locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(page_box_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                page_list_targets.push(page_box_eid);
            }
            SectionPlan::FacingPair {
                first_idx,
                second_idx,
            } => {
                // Facing Page (`com.amazon.adapter.common.i.a.f`, `yj.v.f.p`, `kcflocationmap.creator.c`):
                // PT has `layout: facing_page ($438)` with NO `$66`/`$67`/`$140`; storyline has EXACTLY TWO
                // `$156: $326 scale_fit` children (`$66`, `$67`, `$140: $320`), and BOTH child EIDs go in `$550`.
                let tpl_eid = alloc_eid();
                sec_eid_lens.push((tpl_eid, 1));

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (156, IonValue::Symbol(438)), // facing_page
                    (159, IonValue::Symbol(270)),
                ];
                append_template_hints(
                    &mut tpl,
                    page_uses_virtual(first_idx) || page_uses_virtual(second_idx),
                );
                page_templates.push(IonValue::Struct(tpl));

                for &p_idx in &[first_idx, second_idx] {
                    let page_box_eid = alloc_eid();
                    if p_idx == first_idx {
                        section_first_eids.push((first_idx, page_box_eid));
                    }
                    page_first_eids[p_idx] = page_box_eid;
                    sec_eid_lens.push((page_box_eid, 1));
                    let w = pages[p_idx].width as i128;
                    let h = pages[p_idx].height as i128;

                    let nodes = build_page_nodes(
                        p_idx,
                        &mut alloc_eid,
                        &mut sec_eid_lens,
                        &mut sec_res_deps,
                        &mut sec_opt_deps,
                        &mut symtab,
                        &mut entities,
                        &mut contains,
                        &mut gv_style_map,
                        &mut backdrop_style_map,
                    );
                    story_items.push(IonValue::Struct(vec![
                        (155, IonValue::Int(page_box_eid as i128)),
                        (66, IonValue::Int(w)),
                        (67, IonValue::Int(h)),
                        (156, IonValue::Symbol(326)), // scale_fit
                        (140, IonValue::Symbol(320)), // center
                        (159, IonValue::Symbol(270)),
                        (146, IonValue::List(nodes)),
                    ]));
                    fixed_locations.push(IonValue::Struct(vec![
                        (155, IonValue::Int(page_box_eid as i128)),
                        (143, IonValue::Int(0)),
                    ]));
                    page_list_targets.push(page_box_eid);
                }
            }
        }

        // Emit $260 section & $259 storyline
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(page_templates)),
            ])),
        });
        contains.push(IonValue::Symbol(sec_sid));
        if !story_items.is_empty() {
            entities.push(KfxEntity {
                ftype: 259,
                fid: Some(story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(story_sid)),
                    (146, IonValue::List(story_items)),
                ])),
            });
            contains.push(IonValue::Symbol(story_sid));
        }
        if !sec_res_deps.is_empty() {
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (254, IonValue::List(sec_res_deps)),
            ]));
        }
        if !sec_opt_deps.is_empty() {
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (255, IonValue::List(sec_opt_deps)),
            ]));
        }
        fixed_section_records.push((sec_sid, sec_eid_lens));
        let done_plans = sec_idx + 1;
        if layout_throttler.should_emit_strided(done_plans, total_plans, 8) {
            progress(
                &format!(
                    "Building the comic · building layouts & navigation ({done_plans} of {total_plans})"
                ),
                layout_start + layout_span * (done_plans as f32 / total_plans as f32),
            );
        }
    }

    for (page_idx, reflow_tpl_eid) in reflow_first_eids {
        if let Some(&fixed_eid) = page_first_eids.get(page_idx) {
            switch_mappings.push(SwitchMapping {
                fixed_section_eid: fixed_eid,
                reflow_section_eid: reflow_tpl_eid,
            });
        }
    }

    // Assemble `$550 location_map` in exact `$169` / `$264` / `$265` reading order
    // (reflow locations first, fixed locations second) so PIDs are strictly ascending.
    let locations: Vec<IonValue> = reflow_locations
        .into_iter()
        .chain(fixed_locations)
        .collect();

    // Build $264 position_map & $265 position_id_map in exact $169 reading order
    // (When dual reading order is active, $169 lists $351 reflow first, then $701 fixed.)
    let mut positions: Vec<IonValue> =
        Vec::with_capacity(reflow_section_records.len() + fixed_section_records.len());
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 6 + 1);
    let mut cur_pid: i64 = 0;
    for (sec_sid, eid_lens) in reflow_section_records
        .into_iter()
        .chain(fixed_section_records)
    {
        let mut eids = Vec::with_capacity(eid_lens.len());
        for (eid, pid_len) in eid_lens {
            eids.push(IonValue::Int(eid as i128));
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int(eid as i128)),
            ]));
            cur_pid += pid_len.max(1);
        }
        positions.push(IonValue::Struct(vec![
            (181, IonValue::List(eids)),
            (174, IonValue::Symbol(sec_sid)),
        ]));
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    // Emit $145 content fragment if any text popups or dual-reading text strings were collected
    let emitted_content_fragment = !popup_strings.is_empty();
    if let Some(c_sid) = popup_content_sid
        && emitted_content_fragment
    {
        entities.push(KfxEntity {
            ftype: 145,
            fid: Some(c_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(c_sid)),
                (
                    146,
                    IonValue::List(popup_strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
        contains.push(IonValue::Symbol(c_sid));
    }

    // Reading orders (single fixed vs switchable dual reading orders)
    let reading_order = if !reflow_section_sids.is_empty() {
        build_dual_reading_orders(&reflow_section_sids, &fixed_section_sids)
    } else {
        IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (
                170,
                IonValue::List(
                    fixed_section_sids
                        .iter()
                        .copied()
                        .map(IonValue::Symbol)
                        .collect(),
                ),
            ),
        ])])
    };

    // $585 content_features — emit ONLY features genuinely present in the book.
    // Per Amazon `com.amazon.adapter.common.n.a.t` & `a.a.c`, `yj_has_text_popups` and
    // `yj_publisher_panels` are strictly mutually exclusive.
    let mut features = vec![feature_entry(
        "com.amazon.yjconversion",
        "yj_non_pdf_fixed_layout",
        2,
        0,
    )];
    if has_text_popups {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_has_text_popups",
            1,
            0,
        ));
    } else if has_guided_view_panels {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_publisher_panels",
            3,
            0,
        ));
    }
    if has_facing_spread {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_facing_page",
            1,
            0,
        ));
    }
    if has_dps {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_double_page_spread",
            1,
            0,
        ));
    }
    if has_hdv_overlapped_tiles {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 2, 0));
    } else if has_hdv_tiles {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 1, 0));
    }
    if has_jpeg_rst_marker {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
            0,
        ));
    }
    if has_thumbnails {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_thumbnails_present",
            1,
            0,
        ));
    }
    if options.webtoon_scroll {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_forced_continuous_scroll",
            1,
            0,
        ));
    }
    if rtl {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_direction_rtl",
            1,
            0,
        ));
    }
    if !reflow_section_sids.is_empty() {
        features.push(dual_reading_order_feature_entry());
    }
    features.push(feature_entry("SDK.Marker", "CanonicalFormat", 1, 0));

    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    // On Kindle firmware 5.20.x (`KPPMainAppV2` `KUXRenderingInterface` + `ReadingViewControllerFactory`),
    // emitting `yj_fixed_layout = 1` alongside `yj_has_text_popups = 1` forces `EnabledReadingFeatures[2] = 1`
    // and routes the book to `GenericFixedFormatViewController` (generic pan-zoom only, disabling BOTH
    // text popups and image panel zoom). Likewise, `WebtoonsReadingViewController` (selected when
    // `libYJR` `getIntCapability("yj_forced_continuous_scroll")` returns `1`) is preempted by
    // `GenericFixedFormatViewController` and `GuidedViewController` if `yj_fixed_layout` or
    // `yj_publisher_panels` are set.
    let mut cap_entries = Vec::new();
    if has_text_popups {
        cap_entries.push(kv("yj_has_text_popups", IonValue::Int(1)));
        cap_entries.push(kv("has_text_popups", IonValue::Int(1)));
        cap_entries.push(kv("continuous_popup_progression", IonValue::Int(1)));
    } else if options.webtoon_scroll {
        cap_entries.push(kv(
            "yj_default_navigation_mode",
            IonValue::String("swipe_and_scroll".into()),
        ));
        cap_entries.push(kv("yj_forced_continuous_scroll", IonValue::Int(1)));
    } else {
        cap_entries.push(kv("yj_fixed_layout", IonValue::Int(1)));
        if has_guided_view_panels {
            cap_entries.push(kv("yj_publisher_panels", IonValue::Int(1)));
        }
    }
    if has_facing_spread {
        cap_entries.push(kv("yj_facing_page", IonValue::Int(1)));
    }
    if has_dps {
        cap_entries.push(kv("yj_double_page_spread", IonValue::Int(1)));
    }
    if options.webtoon_scroll && has_text_popups {
        cap_entries.push(kv(
            "yj_default_navigation_mode",
            IonValue::String("swipe_and_scroll".into()),
        ));
        cap_entries.push(kv("yj_forced_continuous_scroll", IonValue::Int(1)));
    }

    let language = options
        .extra_metadata
        .language
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("en-US");
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
        kv("cover_image", IonValue::String(cover_image_name.into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(language.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(title.into())),
    ];
    if has_dual_reading_order {
        title_entries.push(kv(
            "periodicals_generation_V2",
            IonValue::String("true".into()),
        ));
    }
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    if let Some(ref pub_name) = options.extra_metadata.publisher
        && !pub_name.trim().is_empty()
    {
        title_entries.push(kv("publisher", IonValue::String(pub_name.trim().into())));
    }
    if let Some(ref desc) = options.extra_metadata.description
        && !desc.trim().is_empty()
    {
        title_entries.push(kv("description", IonValue::String(desc.trim().into())));
    }
    if let Some(ref date) = options.extra_metadata.issue_date
        && !date.trim().is_empty()
    {
        title_entries.push(kv("issue_date", IonValue::String(date.trim().into())));
    }
    if let Some(ref ill) = options.extra_metadata.illustrator
        && !ill.trim().is_empty()
    {
        title_entries.push(kv("illustrator", IonValue::String(ill.trim().into())));
    }
    let effective_title_pron = options
        .extra_metadata
        .sort_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            options
                .extra_metadata
                .title_pronunciation
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(tp) = effective_title_pron {
        title_entries.push(kv("title_pronunciation", IonValue::String(tp.into())));
    }
    let effective_author_pron = options
        .extra_metadata
        .author_sort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            options
                .extra_metadata
                .author_pronunciation
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(ap) = effective_author_pron {
        title_entries.push(kv("author_pronunciation", IonValue::String(ap.into())));
    }
    let mut ebook_entries = vec![kv("selection", IonValue::String("enabled".into()))];
    if !page_list_targets.is_empty() {
        ebook_entries.push(kv(
            "user_visible_labeling",
            IonValue::String("page_exclusive".into()),
        ));
    }
    if options.webtoon_scroll {
        ebook_entries.push(kv(
            "book_orientation_lock",
            IonValue::String("portrait".into()),
        ));
    } else if has_facing_spread || has_dps {
        ebook_entries.push(kv("book_orientation_lock", IonValue::String("none".into())));
    }

    let mut meta_cats = vec![
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_capability_metadata".into())),
            (258, IonValue::List(cap_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (258, IonValue::List(title_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_ebook_metadata".into())),
            (258, IonValue::List(ebook_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_audit_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    kv("file_creator", IonValue::String("Kindle Thing".into())),
                    kv(
                        "creator_version",
                        IonValue::String(env!("CARGO_PKG_VERSION").into()),
                    ),
                ]),
            ),
        ]),
    ];
    if let Some(kt_cat) = crate::engine::kfx::build_kindle_thing_metadata_category(
        options.extra_metadata.series_name.as_deref().unwrap_or(""),
        options
            .extra_metadata
            .series_position
            .as_deref()
            .unwrap_or(""),
        &options.extra_metadata.tags,
    ) {
        meta_cats.push(kt_cat);
    }

    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(meta_cats))])),
    });

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let dir_sid = if rtl { 375 } else { 376 };
    let mut doc_data_fields = vec![
        (16, IonValue::dec_int(16)),
        (560, IonValue::Symbol(557)),
        (8, IonValue::Int(next_eid as i128)), // max_id
        (192, IonValue::Symbol(dir_sid)),
        (581, IonValue::Symbol(441)), // pan_zoom: enabled
        (169, reading_order),
    ];
    if has_guided_view_panels {
        // Only emit `$665: $666` (`yj.guided_view`) for pure comic/manga Guided View books.
        // In `TEXT_POPUP_EXPERIENCE` (`yj_has_text_popups = 1`), `$665` MUST be omitted
        // (`com.amazon.adapter.common.i.a.e.g()`) so Kindle runs the Text Popup Overlay renderer.
        doc_data_fields.push((665, IonValue::Symbol(666))); // yj.comic_panel_view_mode: yj.guided_view
    }
    if options.auto_contrast {
        doc_data_fields.push((668, IonValue::Symbol(441)));
    }
    if !switch_mappings.is_empty() {
        doc_data_fields.push((702, build_reading_order_switch_map(&switch_mappings)));
    }
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(doc_data_fields)),
    });

    // $389 book_navigation (TOC + page_list + thumbnails + scrubbers + landmarks)
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = toc_nav_id {
        let toc_units: Vec<IonValue> = pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| {
                let label = page.chapter.as_ref()?;
                let eid = page_first_eids[index];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(label.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !toc_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(toc_units)),
                ])),
            ));
        }
    }

    // Spec-compliant comic page numbers ($237 page_list) — 1 sequential entry per page
    // (including 2 consecutive entries for 2-child facing-page spreads).
    let page_list_units: Vec<IonValue> = page_list_targets
        .iter()
        .enumerate()
        .map(|(idx, &target_eid)| {
            IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String((idx + 1).to_string()))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(target_eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ])),
            )
        })
        .collect();
    if !page_list_units.is_empty() {
        let nav_pagelist_sid = symtab.intern("nav_page_list");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(237)), // page_list
                (239, IonValue::Symbol(nav_pagelist_sid)),
                (247, IonValue::List(page_list_units)),
            ])),
        ));
    }

    // Feature 6: Thumbnail Scrubber Bar ($214 thumbnails & $213 scrubbers)
    // Per KFX `$393 nav_unit` schema, the thumbnail `$164` resource lives inside `$241 representation`
    // as `$245 icon`, not as a top-level `$175 resource_name` on `$393`.
    if let Some(th_nav_sid) = thumbs_nav_id {
        let thumb_units: Vec<IonValue> = (0..total_pages)
            .filter_map(|i| {
                let t_res = thumb_res_ids[i]?;
                let eid = page_first_eids[i];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![
                                (244, IonValue::String(format!("Page {}", i + 1))),
                                (245, IonValue::Symbol(t_res)),
                            ]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !thumb_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(214)), // thumbnails
                    (239, IonValue::Symbol(th_nav_sid)),
                    (247, IonValue::List(thumb_units)),
                ])),
            ));
        }
    }
    if let Some(sc_nav_sid) = scrubbers_nav_id {
        let scrubber_units: Vec<IonValue> = section_first_eids
            .iter()
            .enumerate()
            .map(|(sec_i, &(page_i, eid))| {
                let mut rep_fields = vec![(244, IonValue::String(format!("{}", sec_i + 1)))];
                if let Some(t_res) = thumb_res_ids[page_i] {
                    rep_fields.push((245, IonValue::Symbol(t_res)));
                }
                let fields = vec![
                    (241, IonValue::Struct(rep_fields)),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ];
                IonValue::Annotated(vec![393], Box::new(IonValue::Struct(fields)))
            })
            .collect();
        if !scrubber_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(213)), // scrubbers
                    (239, IonValue::Symbol(sc_nav_sid)),
                    (247, IonValue::List(scrubber_units)),
                ])),
            ));
        }
    }

    // Landmarks ($236: cover_page + srl)
    let mut landmark_units = vec![IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)), // cover_page
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(page_first_eids[0] as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )];
    let srl_eid = if total_pages > 1 {
        page_first_eids[1]
    } else {
        page_first_eids[0]
    };
    landmark_units.push(IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(396)), // srl
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("Start of Content".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(srl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    ));
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_id)),
            (247, IonValue::List(landmark_units)),
        ])),
    ));
    let book_nav_orders = if !reflow_section_sids.is_empty() {
        let mut reflow_nav = Vec::new();
        if let Some(first_reflow) = switch_mappings.first() {
            let reflow_nav_sid = symtab.intern("nav_reflow");
            reflow_nav.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(236)),
                    (239, IonValue::Symbol(reflow_nav_sid)),
                    (
                        247,
                        IonValue::List(vec![IonValue::Annotated(
                            vec![393],
                            Box::new(IonValue::Struct(vec![
                                (238, IonValue::Symbol(396)), // srl
                                (
                                    241,
                                    IonValue::Struct(vec![(
                                        244,
                                        IonValue::String("Start of Content".into()),
                                    )]),
                                ),
                                (
                                    246,
                                    IonValue::Struct(vec![
                                        (
                                            155,
                                            IonValue::Int(first_reflow.reflow_section_eid as i128),
                                        ),
                                        (143, IonValue::Int(0)),
                                    ]),
                                ),
                            ])),
                        )]),
                    ),
                ])),
            ));
        }
        vec![
            IonValue::Struct(vec![
                (178, IonValue::Symbol(351)),
                (392, IonValue::List(reflow_nav)),
            ]),
            IonValue::Struct(vec![
                (178, IonValue::Symbol(701)),
                (392, IonValue::List(nav_containers)),
            ]),
        ]
    } else {
        vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])]
    };
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(book_nav_orders)),
    });

    // $264, $265, $550, $395, $419
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(offsets)),
    });
    if !options.is_magazine {
        entities.push(KfxEntity {
            ftype: 550,
            fid: None,
            payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
                182,
                IonValue::List(locations),
            )])])),
        });
    }
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

    check_cancelled(cancel)?;
    progress("Building the comic · streaming KFX to disk", stream_start);
    let format_capabilities = if emitted_content_fragment {
        IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])])
    } else {
        IonValue::List(Vec::new())
    };
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities,
        entities,
    };
    let stream_span = 0.99 - stream_start;
    let (expected_len, payload_sha1) =
        container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label = crate::engine::progress::format_bytes_progress(
                "Building the comic · streaming KFX to disk",
                written,
                total,
            );
            progress(&label, stream_start + stream_span * frac);
        })?;
    if expected_len == 0 {
        bail!("The KFX encoder produced no output.");
    }
    progress("Building the comic · complete", 1.0);
    Ok(ValidationSummary {
        content_hash: payload_sha1,
        bytes: expected_len,
        pages: total_pages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::MediaBlob;
    use image::{Rgb, RgbImage};
    use std::fs;

    fn make_page(w: u32, h: u32, draw_panels: bool, chapter: Option<&str>) -> PreparedPage {
        let mut img = RgbImage::from_pixel(w, h, Rgb([250, 250, 250]));
        if draw_panels {
            let rects = [
                (w / 16, h / 20, w * 7 / 16, h * 4 / 10),
                (w * 9 / 16, h / 20, w * 6 / 16, h * 4 / 10),
                (w / 16, h / 2, w * 14 / 16, h * 4 / 10),
            ];
            for (x0, y0, pw, ph) in rects {
                for y in y0..(y0 + ph).min(h) {
                    for x in x0..(x0 + pw).min(w) {
                        let edge = x < x0 + 4 || x + 4 >= x0 + pw || y < y0 + 4 || y + 4 >= y0 + ph;
                        img.put_pixel(
                            x,
                            y,
                            if edge {
                                Rgb([15, 15, 15])
                            } else {
                                Rgb([110, 125, 145])
                            },
                        );
                    }
                }
            }
        }
        let jpeg = encode_opaque_jpeg_rgb(&img, 85).unwrap();
        let len = jpeg.len() as u64;
        PreparedPage {
            blob: MediaBlob::Memory(jpeg),
            width: w,
            height: h,
            source_bytes: len,
            bytes: len,
            color: true,
            format: "jpg".into(),
            psnr: 45.0,
            chapter: chapter.map(str::to_owned),
            source_page_index: 0,
            was_split: false,
            was_webtoon_sliced: false,
            has_rst_marker: false,
        }
    }

    fn feature_names(container: &KfxContainer) -> Vec<String> {
        container
            .root_ion(585)
            .and_then(|f| f.field(590))
            .and_then(IonValue::as_list)
            .map(|list| {
                list.iter()
                    .filter_map(|e| e.field(492).and_then(IonValue::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn emits_virtual_panels_facing_spreads_thumbnails_autocrop_and_conditional_orientation() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-vp-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("manga.kfx");

        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            make_page(600, 900, false, Some("Chapter 1")),
            make_page(600, 900, false, None),
            make_page(1200, 900, false, None), // wide DPS
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            thumbnails: true,
            auto_crop: true,
            auto_contrast: true,
            extra_metadata: ComicExtraMetadata {
                publisher: Some("Shueisha".into()),
                description: Some("A manga test.".into()),
                ..Default::default()
            },
            ..Default::default()
        };

        let id = Uuid::new_v4().to_string();
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Test Manga",
            "Author A",
            "rtl",
            &id,
            Some("B08TEST001"),
            &opts,
            |_, _| {},
        )
        .unwrap();

        let data = fs::read(&out).unwrap();
        let c = KfxContainer::deserialize(&data).unwrap();
        let feats = feature_names(&c);
        assert!(feats.contains(&"yj_non_pdf_fixed_layout".to_owned()));
        assert!(feats.contains(&"yj_facing_page".to_owned()));
        assert!(feats.contains(&"yj_double_page_spread".to_owned()));
        assert!(feats.contains(&"yj_thumbnails_present".to_owned()));
        assert!(!feats.contains(&"yj.conditional_structure".to_owned()));
        assert!(feats.contains(&"yj_direction_rtl".to_owned()));
        assert!(!feats.contains(&"yj_publisher_panels".to_owned()));

        // Cover (c0), paired facing spread p1+p2 (c1), wide connected DPS p3 (c2) => 3 sections
        let secs = c
            .root_ion(258)
            .and_then(|m| m.field(169))
            .and_then(IonValue::as_list)
            .unwrap()[0]
            .field(170)
            .and_then(IonValue::as_list)
            .unwrap();
        assert_eq!(secs.len(), 3);

        // Verify c1 is a real Amazon 2-child `$438 facing_page` section:
        // - PT has `$156: $438`, `$434: $441`, `$668: $441`, NO `$66`/`$67`/`$140`, NO bogus scalar `$645`
        // - Storyline `l1` has EXACTLY 2 `$156: $326 scale_fit` children (`$66`, `$67`, `$140: $320`)
        let c1_sid = secs[1].as_symbol().unwrap();
        let c1 = c.entity_ion(260, c1_sid).unwrap();
        let tpls1 = c1.field(141).and_then(IonValue::as_list).unwrap();
        assert_eq!(tpls1.len(), 1);
        assert_eq!(tpls1[0].field(434).and_then(IonValue::as_symbol), Some(441));
        assert_eq!(tpls1[0].field(156).and_then(IonValue::as_symbol), Some(438));
        assert!(tpls1[0].field(66).is_none());
        assert!(tpls1[0].field(67).is_none());
        assert!(tpls1[0].field(140).is_none());
        assert!(tpls1[0].field(435).is_none());
        assert!(tpls1[0].field(645).is_none());
        assert_eq!(tpls1[0].field(668).and_then(IonValue::as_symbol), Some(441));
        let l1_sid = tpls1[0].field(176).and_then(IonValue::as_symbol).unwrap();
        let l1 = c.entity_ion(259, l1_sid).unwrap();
        let l1_children = l1.field(146).and_then(IonValue::as_list).unwrap();
        assert_eq!(l1_children.len(), 2);
        for child in l1_children {
            assert_eq!(child.field(156).and_then(IonValue::as_symbol), Some(326));
            assert_eq!(child.field(140).and_then(IonValue::as_symbol), Some(320));
            assert_eq!(child.field(66).and_then(IonValue::as_i64), Some(600));
            assert_eq!(child.field(67).and_then(IonValue::as_i64), Some(900));
        }

        // Verify Amazon Connected Page Spread (`$156: $323`, `$656: true`, `$655: 2`) on c2 with 1 scale_fit child
        let c2_sid = secs[2].as_symbol().unwrap();
        let c2 = c.entity_ion(260, c2_sid).unwrap();
        let dps_tpl = &c2.field(141).and_then(IonValue::as_list).unwrap()[0];
        assert_eq!(dps_tpl.field(156).and_then(IonValue::as_symbol), Some(323));
        assert_eq!(dps_tpl.field(656), Some(&IonValue::Bool(true)));
        assert_eq!(dps_tpl.field(655).and_then(IonValue::as_i64), Some(2));
        assert!(dps_tpl.field(66).is_none());
        assert!(dps_tpl.field(67).is_none());
        assert!(dps_tpl.field(140).is_none());
        let l2_sid = dps_tpl.field(176).and_then(IonValue::as_symbol).unwrap();
        let l2 = c.entity_ion(259, l2_sid).unwrap();
        let l2_children = l2.field(146).and_then(IonValue::as_list).unwrap();
        assert_eq!(l2_children.len(), 1);
        assert_eq!(
            l2_children[0].field(156).and_then(IonValue::as_symbol),
            Some(326)
        );
        assert!(c.root_ion(538).unwrap().field(645).is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn emits_guided_view_panels_hdv_tiles_text_popups_webtoon_scroll_and_dual_reading() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-gv-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("comic.kfx");

        let mut pages = vec![
            make_page(600, 900, false, None),
            make_page(2100, 1400, true, None), // triggers HDV tiling (>1920) + Guided View panels!
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::GuidedView,
            facing_pages: false,
            webtoon_scroll: true,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
            thumbnails: true,
            page_annotations: vec![
                ComicPageAnnotations {
                    reflow_text: Some("Cover page text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    popups: vec![ComicTextPopup {
                        ordinal: 1,
                        source_rect: PanelRect {
                            x: 100,
                            y: 100,
                            width: 300,
                            height: 200,
                        },
                        popup_rect: PanelRect {
                            x: 80,
                            y: 80,
                            width: 420,
                            height: 260,
                        },
                        text: "Hello Kindle popup!".into(),
                        font_size_pt: 14,
                        bg_argb: 0x00FF_FFFF, // non-opaque input; must be forced to 0xFFFF_FFFF
                        fg_argb: 0x0011_2233, // non-opaque input; must be forced to 0xFF11_2233
                    }],
                    reflow_text: Some("Page 2 speech bubble dialogue.".into()),
                    ..Default::default()
                },
            ],
            extra_metadata: ComicExtraMetadata {
                publisher: Some("Test Publisher".into()),
                illustrator: Some("Test Illustrator".into()),
                series_name: Some("Ignored Series".into()),
                series_position: Some("1".into()),
                sort_title: Some("Guided Comic Sort".into()),
                author_sort: Some("Artist, Test".into()),
                tags: vec!["Action".into(), "Sci-Fi".into()],
                ..Default::default()
            },
            ..Default::default()
        };

        let id = Uuid::new_v4().to_string();
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Guided Comic",
            "Artist",
            "ltr",
            &id,
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let data = fs::read(&out).unwrap();
        let c = KfxContainer::deserialize(&data).unwrap();
        let feats = feature_names(&c);
        // Books containing text popups run in Amazon `TEXT_POPUP_EXPERIENCE` (`yj_has_text_popups`
        // v1.0) and MUST NOT emit conflicting `yj_publisher_panels` alongside it.
        assert!(feats.contains(&"yj_has_text_popups".to_owned()));
        assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
        assert!(feats.contains(&"yj_hdv".to_owned()));
        assert!(feats.contains(&"yj_forced_continuous_scroll".to_owned()));
        // Regular PDOC/EBOK fixed-layout books must NEVER emit magazine dual reading orders even
        // when `reflow_text` annotations are supplied.
        assert!(!feats.contains(&"multiple_reading_orders-switchable".to_owned()));
        assert!(
            c.symtab.lookup("s_reflow_text").is_none(),
            "s_reflow_text must not be emitted when dual reading order is inactive"
        );

        // Verify `$585` feature versions: `yj_has_text_popups` v1.0 and `yj_forced_continuous_scroll` v1.0
        let feat_version = |name: &str| -> Option<(i64, i64)> {
            c.root_ion(585)?
                .field(590)?
                .as_list()?
                .iter()
                .find(|e| e.field(492).and_then(IonValue::as_str) == Some(name))
                .and_then(|e| e.field(589))
                .and_then(|v| v.field(SID_VERSION))
                .and_then(|v| Some((v.field(587)?.as_i64()?, v.field(588)?.as_i64()?)))
        };
        assert_eq!(feat_version("yj_has_text_popups"), Some((1, 0)));
        assert_eq!(feat_version("yj_forced_continuous_scroll"), Some((1, 0)));

        // Verify `$490` capability & title metadata (`yj_has_text_popups = 1`,
        // `continuous_popup_progression = 1`, no `yj_publisher_panels`)
        let meta_entries = |cat: &str| -> Vec<(String, IonValue)> {
            c.root_ion(490)
                .unwrap()
                .field(491)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .find(|g| g.field(495).and_then(IonValue::as_str) == Some(cat))
                .and_then(|g| g.field(258))
                .and_then(IonValue::as_list)
                .unwrap()
                .iter()
                .filter_map(|kv| {
                    Some((kv.field(492)?.as_str()?.to_owned(), kv.field(307)?.clone()))
                })
                .collect()
        };
        let cap_meta = meta_entries("kindle_capability_metadata");
        assert!(
            cap_meta
                .iter()
                .any(|(k, v)| k == "yj_forced_continuous_scroll" && v.as_i64() == Some(1))
        );
        assert!(
            cap_meta
                .iter()
                .any(|(k, v)| k == "yj_has_text_popups" && v.as_i64() == Some(1))
        );
        assert!(
            cap_meta
                .iter()
                .any(|(k, v)| k == "continuous_popup_progression" && v.as_i64() == Some(1))
        );
        assert!(!cap_meta.iter().any(|(k, _)| k == "yj_publisher_panels"));
        let title_meta = meta_entries("kindle_title_metadata");
        for forbidden_key in [
            "series_name",
            "series_position",
            "title_sort",
            "author_sort",
            "subject",
            "periodicals_generation_V2",
        ] {
            assert!(
                !title_meta.iter().any(|(k, _)| k == forbidden_key),
                "non-standard metadata key `{forbidden_key}` must not be emitted in $490"
            );
        }
        assert!(title_meta.iter().any(|(k, v)| k == "title_pronunciation" && v.as_str() == Some("Guided Comic Sort")));
        assert!(
            title_meta
                .iter()
                .any(|(k, v)| k == "author_pronunciation" && v.as_str() == Some("Artist, Test"))
        );
        assert!(
            title_meta
                .iter()
                .any(|(k, v)| k == "publisher" && v.as_str() == Some("Test Publisher"))
        );
        assert!(
            title_meta
                .iter()
                .any(|(k, v)| k == "illustrator" && v.as_str() == Some("Test Illustrator"))
        );

        // Verify `TEXT_POPUP_EXPERIENCE` omits `$665 yj.comic_panel_view_mode`,
        // single $351 reading order (no $701/$702), no $830
        let doc = c.root_ion(538).unwrap();
        assert!(
            doc.field(665).is_none(),
            "TEXT_POPUP_EXPERIENCE must omit $665 yj.comic_panel_view_mode"
        );
        assert!(doc.field(830).is_none());
        assert!(
            doc.field(702).is_none(),
            "regular PDOC/EBOK comic must not emit $702 reading_order_switch_map"
        );
        let ro_list = doc.field(169).unwrap().as_list().unwrap();
        assert_eq!(
            ro_list.len(),
            1,
            "regular PDOC/EBOK comic must have exactly 1 reading order"
        );
        assert_eq!(
            ro_list[0].field(178).and_then(IonValue::as_symbol),
            Some(351)
        );
        let ro_secs: Vec<u32> = ro_list[0]
            .field(170)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|s| s.as_symbol().unwrap())
            .collect();
        assert_eq!(
            ro_secs,
            vec![
                c.symtab.lookup("c0").unwrap(),
                c.symtab.lookup("c1").unwrap(),
            ]
        );

        // Verify C3 + C7: `$264`, `$265`, and `$550` are strictly monotonically ascending in both EID and PID
        let pos_map_eids: Vec<i64> = c
            .root_ion(264)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .flat_map(|s| s.field(181).unwrap().as_list().unwrap().iter())
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert!(
            pos_map_eids.windows(2).all(|w| w[0] < w[1]),
            "$264 EIDs must be strictly ascending: {pos_map_eids:?}"
        );
        let pid_map = c.root_ion(265).unwrap().as_list().unwrap();
        let mut pid_by_eid: FxHashMap<i64, i64> = FxHashMap::default();
        let mut prev_pid = -1i64;
        let mut prev_eid = -1i64;
        for entry in &pid_map[..pid_map.len() - 1] {
            let pid = entry.field(184).unwrap().as_i64().unwrap();
            let eid = entry.field(185).unwrap().as_i64().unwrap();
            assert!(pid > prev_pid, "$265 PIDs must be strictly ascending");
            assert!(eid > prev_eid, "$265 EIDs must be strictly ascending");
            prev_pid = pid;
            prev_eid = eid;
            pid_by_eid.insert(eid, pid);
        }
        let loc_pids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
            .field(182)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|l| {
                *pid_by_eid
                    .get(&l.field(155).unwrap().as_i64().unwrap())
                    .unwrap()
            })
            .collect();
        assert!(
            loc_pids.windows(2).all(|w| w[0] < w[1]),
            "$550 location_map PIDs must be strictly ascending across dual reading orders: {loc_pids:?}"
        );

        // Verify page 1 storyline: activations sorted/renumbered 1..=N, exact Amazon `$157: s_gv_N`
        // deduplicated styles (NO inline `$183`/`$58`/`$59`/`$56`/`$57`/`$476`/`$70`/`$72`),
        // full-page `$439` with backdrop child 0 + clip/popup child 1 + per-popup `$157` text style.
        let is_px_dim = |val: Option<&IonValue>| -> bool {
            val.is_some_and(|v| {
                v.field(306).and_then(IonValue::as_symbol) == Some(319) && v.field(307).is_some()
            })
        };
        let assert_no_inline_gv_style_props = |node: &IonValue, label: &str| {
            for field_id in [183u32, 58, 59, 56, 57, 476, 70, 72] {
                assert!(
                    node.field(field_id).is_none(),
                    "{label} must put ${field_id} into its $157 s_gv_N style fragment, not inline"
                );
            }
        };
        let sym_name = |sid: u32| -> Option<&str> {
            sid.checked_sub(c.symtab.local_start())
                .and_then(|idx| c.symtab.local_symbols.get(idx as usize))
                .map(AsRef::as_ref)
        };
        let lookup_gv_style = |node: &IonValue, label: &str| -> (u32, &IonValue) {
            let sid = node
                .field(157)
                .and_then(IonValue::as_symbol)
                .unwrap_or_else(|| panic!("{label} missing $157 style reference"));
            let name = sym_name(sid).unwrap_or("");
            assert!(
                name.starts_with("s_gv_"),
                "{label} $157 style must be s_gv_N, got '{name}'"
            );
            let st = c
                .entity_ion(157, sid)
                .unwrap_or_else(|| panic!("missing $157 entity for {name}"));
            assert_eq!(st.field(173).and_then(IonValue::as_symbol), Some(sid));
            assert_eq!(st.field(183).and_then(IonValue::as_symbol), Some(324));
            assert!(is_px_dim(st.field(58)));
            assert!(is_px_dim(st.field(59)));
            assert!(is_px_dim(st.field(56)));
            assert!(is_px_dim(st.field(57)));
            (sid, st)
        };
        let l1_sid = c.symtab.lookup("l1").unwrap();
        let l1_root_items = c
            .entity_ion(259, l1_sid)
            .unwrap()
            .field(146)
            .unwrap()
            .as_list()
            .unwrap();
        // Page 1 (2100x1400) is a wide DPS, so its storyline wraps the page nodes inside 1 `scale_fit` container.
        let l1_items = if l1_root_items.len() == 1
            && l1_root_items[0].field(156).and_then(IonValue::as_symbol) == Some(326)
        {
            l1_root_items[0].field(146).unwrap().as_list().unwrap()
        } else {
            l1_root_items
        };

        // Verify all EIDs in `$146` tree traversal order are strictly ascending
        fn collect_tree_eids(nodes: &[IonValue], out: &mut Vec<i64>) {
            for node in nodes {
                if let Some(eid) = node.field(155).and_then(IonValue::as_i64) {
                    out.push(eid);
                }
                if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                    collect_tree_eids(children, out);
                }
            }
        }
        let mut tree_eids = Vec::new();
        collect_tree_eids(l1_root_items, &mut tree_eids);
        assert!(
            tree_eids.windows(2).all(|w| w[0] < w[1]),
            "storyline `$146` EIDs must be strictly ascending in tree traversal order: {tree_eids:?}"
        );

        let mut seen_ordinals: Vec<i64> = Vec::new();
        let mut act_targets: Vec<i64> = Vec::new();
        let mut target_eids: Vec<i64> = Vec::new();
        let mut saw_popup_target = false;
        let mut saw_panel_target = false;
        let popup_res_sid = c
            .symtab
            .lookup("e_popup_0")
            .expect("rasterized popup card resource e_popup_0");
        let popup_res = c
            .entity_ion(164, popup_res_sid)
            .expect("missing $164 for e_popup_0");
        assert_eq!(
            popup_res.field(161).and_then(IonValue::as_symbol),
            Some(285)
        );
        assert!(popup_res.field(422).is_some());
        assert!(popup_res.field(423).is_some());

        for node in l1_items {
            if let Some(ord) = node.field(427).and_then(IonValue::as_i64) {
                assert_eq!(node.field(159).and_then(IonValue::as_symbol), Some(270));
                assert_no_inline_gv_style_props(node, "activation box");
                let (_, act_st) = lookup_gv_style(node, "activation box");
                assert!(act_st.field(476).is_none());
                assert!(act_st.field(70).is_none());
                assert!(act_st.field(72).is_none());
                let act_list = node.field(426).unwrap().as_list().unwrap();
                act_targets.push(act_list[0].field(163).unwrap().as_i64().unwrap());
                seen_ordinals.push(ord);
            }
            if node.field(159).and_then(IonValue::as_symbol) == Some(439) {
                target_eids.push(node.field(155).unwrap().as_i64().unwrap());
                assert!(
                    node.field(427).is_none(),
                    "$439 zoom_target must not carry duplicate $427"
                );
                assert_no_inline_gv_style_props(node, "$439 zoom_target");
                let (_, tgt_st) = lookup_gv_style(node, "$439 zoom_target");
                assert!(tgt_st.field(476).is_none());

                let children = node.field(146).unwrap().as_list().unwrap();
                assert_eq!(
                    children.len(),
                    2,
                    "$439 must contain 2 children: [$270 backdrop ($429), $270 clip ($476) -> $271]"
                );
                // Child 0: zero-sized `$270` placeholder in TEXT_POPUP_EXPERIENCE (omitting `$429`)
                // so KPPMainAppV2's `PopupPanelView` does not paint an unscaled gray scrim box.
                assert_eq!(
                    children[0].field(159).and_then(IonValue::as_symbol),
                    Some(270)
                );
                assert!(children[0].field(429).is_none());
                let (_, ph_st) = lookup_gv_style(&children[0], "$439 zero-sized placeholder");
                assert_eq!(
                    ph_st.field(56).and_then(|v| v.field(307)),
                    Some(&IonValue::dec_int(0))
                );
                assert_eq!(
                    ph_st.field(57).and_then(|v| v.field(307)),
                    Some(&IonValue::dec_int(0))
                );
                // Child 1: clipped `$270` holding `$271` image (`e1` panel crop or `e_popup_0` card)
                let clip_box = &children[1];
                assert_eq!(clip_box.field(159).and_then(IonValue::as_symbol), Some(270));
                assert_no_inline_gv_style_props(clip_box, "$439 clip box");
                let (_, clip_st) = lookup_gv_style(clip_box, "$439 clip box");
                assert_eq!(clip_st.field(476), Some(&IonValue::Bool(true)));
                let gc = clip_box.field(146).unwrap().as_list().unwrap();
                assert_eq!(gc.len(), 1);
                let img = &gc[0];
                assert_eq!(img.field(159).and_then(IonValue::as_symbol), Some(271));
                assert_no_inline_gv_style_props(img, "$439 inner image");
                let (_, img_st) = lookup_gv_style(img, "$439 inner image");
                assert!(img_st.field(476).is_none());
                let res_sid = img.field(175).and_then(IonValue::as_symbol).unwrap();
                if res_sid == popup_res_sid {
                    saw_popup_target = true;
                } else {
                    saw_panel_target = true;
                }
            }
        }
        // Verify EVERY emitted $157 style is listed in $419 container_entity_map AND referenced >= 1 time.
        let cem_contains: std::collections::HashSet<u32> = c
            .root_ion(SID_ENTITY_MAP)
            .unwrap()
            .field(252)
            .unwrap()
            .as_list()
            .unwrap()[0]
            .field(181)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(IonValue::as_symbol)
            .collect();
        fn collect_style_refs(val: &IonValue, out: &mut std::collections::HashSet<u32>) {
            match val {
                IonValue::Struct(fields) => {
                    for (k, v) in fields {
                        if *k == 157 || *k == 429 {
                            let inner = match v {
                                IonValue::Annotated(_, b) => b.as_ref(),
                                other => other,
                            };
                            if let Some(s) = inner.as_symbol() {
                                out.insert(s);
                            }
                        }
                        collect_style_refs(v, out);
                    }
                }
                IonValue::List(items) | IonValue::SExp(items) => {
                    for item in items {
                        collect_style_refs(item, out);
                    }
                }
                IonValue::Annotated(_, inner) => collect_style_refs(inner, out),
                _ => {}
            }
        }
        let mut referenced_styles = std::collections::HashSet::new();
        for ent in c.entities.iter().filter(|e| e.ftype == 259) {
            if let EntityPayload::Ion(ref v) = ent.payload {
                collect_style_refs(v, &mut referenced_styles);
            }
        }
        let emitted_styles: Vec<u32> = c
            .entities
            .iter()
            .filter(|e| e.ftype == 157)
            .map(|e| e.fid.expect("$157 style must have fid"))
            .collect();
        assert!(!emitted_styles.is_empty());
        for style_sid in emitted_styles {
            assert!(
                cem_contains.contains(&style_sid),
                "$157 style {:?} missing from $419 container_entity_map",
                sym_name(style_sid)
            );
            assert!(
                referenced_styles.contains(&style_sid),
                "unreferenced $157 style fragment {:?}",
                sym_name(style_sid)
            );
        }
        let expected_ords: Vec<i64> = (1..=(seen_ordinals.len() as i64)).collect();
        assert_eq!(
            seen_ordinals, expected_ords,
            "colliding panel/popup ordinals must be renumbered 1..=N"
        );
        assert_eq!(
            act_targets, target_eids,
            "every activation `$426` target must match its `$439` EID in order"
        );
        assert!(saw_panel_target && saw_popup_target);

        // Verify M4: `$389` thumbnail & scrubber `$393 nav_unit`s carry `$245 icon` inside `$241` and NO top-level `$175`
        let nav_orders = c.root_ion(389).unwrap().as_list().unwrap();
        let mut saw_thumb_icon = false;
        let mut saw_scrubber_icon = false;
        for order in nav_orders {
            for container in order.field(392).unwrap().as_list().unwrap() {
                let inner = match container {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    other => other,
                };
                let nav_type = inner.field(235).and_then(IonValue::as_symbol);
                if matches!(nav_type, Some(213) | Some(214)) {
                    for unit in inner.field(247).unwrap().as_list().unwrap() {
                        let u = match unit {
                            IonValue::Annotated(_, b) => b.as_ref(),
                            other => other,
                        };
                        assert!(
                            u.field(175).is_none(),
                            "$393 nav_unit must not emit top-level $175"
                        );
                        let rep = u.field(241).unwrap();
                        assert!(
                            rep.field(245).and_then(IonValue::as_symbol).is_some(),
                            "$393 $241 must contain $245 icon"
                        );
                        if nav_type == Some(214) {
                            saw_thumb_icon = true;
                        } else {
                            saw_scrubber_icon = true;
                        }
                    }
                }
            }
        }
        assert!(saw_thumb_icon && saw_scrubber_icon);

        // Verify page 1 primary `e1` keeps an SD fallback `$165` JPEG (`<= 1920px`) and references
        // the 512x512 HDV tiled variant `e1-hd` via `$635 yj.variants`.
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1 = c.entity_ion(164, e1_sid).unwrap();
        assert!(e1.field(165).is_some(), "primary e1 must keep SD $165");
        assert!(
            e1.field(422).and_then(IonValue::as_i64).unwrap() <= 1920,
            "primary e1 SD width must be <= 1920"
        );
        let variants = e1.field(635).and_then(IonValue::as_list).unwrap();
        let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
        assert_eq!(variants, &[IonValue::Symbol(e1_hd_sid)]);
        let e1_hd = c.entity_ion(164, e1_hd_sid).unwrap();
        assert!(e1_hd.field(636).is_some());
        assert_eq!(e1_hd.field(637).and_then(IonValue::as_i64), Some(512));
        assert_eq!(e1_hd.field(638).and_then(IonValue::as_i64), Some(512));
        assert_eq!(e1_hd.field(797).and_then(IonValue::as_i64), Some(4));

        // In `TEXT_POPUP_EXPERIENCE` (`has_text_popups`), `$490` MUST omit `yj_fixed_layout`
        // (so Kindle 5.20.3 instantiates `PopupPanelReadingViewController` instead of
        // `GenericFixedFormatViewController`), omit `$429` `s_backdrop_0`, and emit pre-cropped
        // `e_panel_0` resources for image panel targets alongside `e_popup_0`.
        assert!(
            !cap_meta.iter().any(|(k, _)| k == "yj_fixed_layout"),
            "TEXT_POPUP_EXPERIENCE must omit yj_fixed_layout from $490"
        );
        assert!(
            c.symtab.lookup("s_backdrop_0").is_none(),
            "TEXT_POPUP_EXPERIENCE must omit s_backdrop_0"
        );
        assert!(
            c.symtab.lookup("e_panel_0").is_some(),
            "TEXT_POPUP_EXPERIENCE must pre-crop image panels into e_panel_0"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pure_comic_guided_view_emits_publisher_panels_and_backdrop() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-gv-only-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("gv_only.kfx");

        let mut pages = vec![make_page(1000, 1400, true, Some("Ch 1"))];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::GuidedView,
            ..Default::default()
        };
        let id = Uuid::new_v4().to_string();
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Pure Guided Comic",
            "Artist",
            "ltr",
            &id,
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let feats = feature_names(&c);
        assert!(feats.contains(&"yj_publisher_panels".to_owned()));
        assert!(!feats.contains(&"yj_has_text_popups".to_owned()));
        let doc = c.root_ion(538).unwrap();
        assert_eq!(doc.field(665).and_then(IonValue::as_symbol), Some(666));
        let backdrop_sid = c.symtab.lookup("s_backdrop_0").expect("s_backdrop_0");
        let backdrop_ion = c.entity_ion(157, backdrop_sid).unwrap();
        assert!(backdrop_ion.field(70).and_then(IonValue::as_i64).unwrap() >= 0xFF00_0000);
        assert!(backdrop_ion.field(19).is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hdv_tiles_reconstruct_exact_pixels_and_odd_facing_emits_blank_spacer() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-hdv-stitch-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("hdv.kfx");

        // Create a 2200x1400 four-quadrant color image so every tile has distinct RGB
        let (orig_w, orig_h) = (2200u32, 1400u32);
        let mut img = RgbImage::new(orig_w, orig_h);
        for y in 0..orig_h {
            for x in 0..orig_w {
                let px = match (x >= orig_w / 2, y >= orig_h / 2) {
                    (false, false) => Rgb([210, 40, 40]), // top-left red
                    (true, false) => Rgb([40, 200, 50]),  // top-right green
                    (false, true) => Rgb([40, 60, 215]),  // bottom-left blue
                    (true, true) => Rgb([220, 200, 40]),  // bottom-right yellow
                };
                img.put_pixel(x, y, px);
            }
        }
        let jpg = encode_opaque_jpeg_rgb(&img, 95).unwrap();
        let bytes_len = jpg.len() as u64;
        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            PreparedPage {
                blob: MediaBlob::Memory(jpg),
                format: "jpg".into(),
                width: orig_w,
                height: orig_h,
                bytes: bytes_len,
                source_bytes: bytes_len,
                color: true,
                psnr: 0.0,
                chapter: None,
                source_page_index: 1,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
            make_page(600, 900, false, None), // odd trailing portrait page => stays clean standalone scale_fit
        ];

        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 6,
            thumbnails: false,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "HDV Stitch Test",
            "Tester",
            "rtl",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        // Verify odd trailing interior page does NOT emit a storyline-less $432 blank spacer
        let has_blank_spacer = c.entities.iter().any(|e| {
            e.ftype == 260
                && matches!(&e.payload, EntityPayload::Ion(v) if v
                    .field(141)
                    .and_then(IonValue::as_list)
                    .is_some_and(|tpls| tpls.iter().any(|t| t.field(156).and_then(IonValue::as_symbol) == Some(432))))
        });
        assert!(
            !has_blank_spacer,
            "odd trailing page must stay a clean standalone section, not a storyline-less $432 spacer"
        );

        // Reconstruct HDV tiled page variant (e1-hd) using exact Kindle / kfxlib tile-overlap stitching
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1 = c.entity_ion(164, e1_sid).unwrap();
        assert!(e1.field(165).is_some(), "primary e1 must have SD fallback");
        let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
        let e1_hd = c.entity_ion(164, e1_hd_sid).unwrap();
        let pad = e1_hd.field(797).and_then(IonValue::as_i64).unwrap() as u32;
        assert_eq!(pad, 6);
        let tile_rows = e1_hd.field(636).and_then(IonValue::as_list).unwrap();
        let mut stitched = RgbImage::new(orig_w, orig_h);
        let mut dst_y = 0u32;
        for (row_idx, row_val) in tile_rows.iter().enumerate() {
            let cols = row_val.as_list().unwrap();
            let mut dst_x = 0u32;
            let mut row_adv_h = 0u32;
            for (col_idx, loc_val) in cols.iter().enumerate() {
                let loc = loc_val.as_str().unwrap();
                let raw_sid = c.symtab.lookup(loc).unwrap();
                let raw = c.entity_raw(SID_RAW_MEDIA, raw_sid).unwrap();
                let tile = image::load_from_memory(raw).unwrap().to_rgb8();
                let (tw, th) = tile.dimensions();
                let crop_l = if col_idx == 0 { 0 } else { pad };
                let crop_t = if row_idx == 0 { 0 } else { pad };
                let crop_r = if col_idx + 1 == cols.len() { 0 } else { pad };
                let crop_b = if row_idx + 1 == tile_rows.len() {
                    0
                } else {
                    pad
                };
                let use_w = tw - crop_l - crop_r;
                let use_h = th - crop_t - crop_b;
                for ty in 0..use_h {
                    for tx in 0..use_w {
                        stitched.put_pixel(
                            dst_x + tx,
                            dst_y + ty,
                            *tile.get_pixel(crop_l + tx, crop_t + ty),
                        );
                    }
                }
                dst_x += use_w;
                row_adv_h = use_h;
            }
            assert_eq!(dst_x, orig_w, "stitched row {row_idx} width mismatch");
            dst_y += row_adv_h;
        }
        assert_eq!(dst_y, orig_h, "stitched total height mismatch");

        // Verify all 4 quadrants survived overlap tiling with accurate colors
        let near = |a: Rgb<u8>, b: Rgb<u8>| {
            (a[0] as i32 - b[0] as i32).abs() <= 15
                && (a[1] as i32 - b[1] as i32).abs() <= 15
                && (a[2] as i32 - b[2] as i32).abs() <= 15
        };
        assert!(near(*stitched.get_pixel(100, 100), Rgb([210, 40, 40])));
        assert!(near(*stitched.get_pixel(2050, 100), Rgb([40, 200, 50])));
        assert!(near(*stitched.get_pixel(100, 1300), Rgb([40, 60, 215])));
        assert!(near(*stitched.get_pixel(2050, 1300), Rgb([220, 200, 40])));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn high_res_western_comic_monolithic_mode_keeps_valid_entity_dependencies_and_symbols() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-scribe-cs-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("western.kfx");

        let mut settings = crate::settings::Settings::default();
        assert!(settings.hdv_tiles);
        assert!(settings.webtoon_scroll);
        assert!(settings.auto_contrast);
        settings.hdv_tiles = false;
        settings.webtoon_scroll = false;
        let opts = ComicKfxOptions::from_settings(&settings, settings.panel_mode);

        // Standard Western digital comic dimensions (>1920px) + DPS + odd page count
        let mut pages = vec![
            make_page(1988, 3056, false, Some("Cover")),
            make_page(1988, 3056, false, Some("Issue 1")),
            make_page(1988, 3056, false, None),
            make_page(1988, 3056, false, None),
            make_page(3976, 3056, false, None),
        ];
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Western Comic",
            "Author B",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let feats = feature_names(&c);
        assert!(feats.contains(&"yj_non_pdf_fixed_layout".to_owned()));
        assert!(!feats.contains(&"yj_hdv".to_owned()));
        assert!(!feats.contains(&"yj.conditional_structure".to_owned()));
        assert!(!feats.contains(&"yj_forced_continuous_scroll".to_owned()));
        let has_cap_scroll = c
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|g| g.field(495).and_then(IonValue::as_str) == Some("kindle_capability_metadata"))
            .and_then(|g| g.field(258))
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .any(|kv| {
                kv.field(492).and_then(IonValue::as_str) == Some("yj_forced_continuous_scroll")
            });
        assert!(!has_cap_scroll);

        // Page 1 must be a monolithic $165 resource (no $636 HDV tiles)
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1 = c.entity_ion(164, e1_sid).unwrap();
        assert!(e1.field(165).is_some(), "page 1 must use monolithic $165");
        assert!(
            e1.field(636).is_none(),
            "page 1 must not use $636 tiles by default"
        );

        // $419 entity_dependencies: $164 resources only depend on $417 raw_media, while
        // $260 sections depend on both eN and eN_thumb ($164).
        let e1_thumb_sid = c.symtab.lookup("e1_thumb").unwrap();
        let c1_sid = c.symtab.lookup("c1").unwrap();
        let rsrc1_sid = c.symtab.lookup("resource/rsrc1").unwrap();
        let entity_map = c.root_ion(SID_ENTITY_MAP).unwrap();
        let deps = entity_map.field(253).and_then(IonValue::as_list).unwrap();
        let deps_for = |target_sid: u32| -> Vec<u32> {
            deps.iter()
                .find(|d| d.field(155).and_then(IonValue::as_symbol) == Some(target_sid))
                .and_then(|d| d.field(254))
                .and_then(IonValue::as_list)
                .map(|list| list.iter().filter_map(IonValue::as_symbol).collect())
                .unwrap_or_default()
        };
        assert_eq!(deps_for(e1_sid), vec![rsrc1_sid]);
        let c1_deps = deps_for(c1_sid);
        assert!(c1_deps.contains(&e1_sid));
        assert!(c1_deps.contains(&e1_thumb_sid));

        // Ensure no unknown/invented YJ symbols ($172, $435, $440, $830) appear anywhere
        fn has_forbidden_symbol(v: &IonValue) -> bool {
            const FORBIDDEN: [u32; 4] = [172, 435, 440, 830];
            match v {
                IonValue::Symbol(s) => FORBIDDEN.contains(s),
                IonValue::Struct(fields) => fields
                    .iter()
                    .any(|(k, fv)| FORBIDDEN.contains(k) || has_forbidden_symbol(fv)),
                IonValue::List(items) | IonValue::SExp(items) => {
                    items.iter().any(has_forbidden_symbol)
                }
                IonValue::Annotated(ann, inner) => {
                    ann.iter().any(|s| FORBIDDEN.contains(s)) || has_forbidden_symbol(inner)
                }
                _ => false,
            }
        }
        for ent in &c.entities {
            if let EntityPayload::Ion(ref val) = ent.payload {
                assert!(
                    !has_forbidden_symbol(val),
                    "found forbidden YJ symbol in entity ftype={}",
                    ent.ftype
                );
            }
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn jpeg_restart_marker_emits_yj_jpg_rst_marker_present_feature() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-rst-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("rst.kfx");

        let mut p0 = make_page(400, 600, false, None);
        if let MediaBlob::Memory(ref mut bytes) = p0.blob {
            // Insert a synthetic RST0 marker before EOI
            let insert_at = bytes.len().saturating_sub(2);
            bytes.splice(insert_at..insert_at, [0xFF, 0xD0]);
        }
        let mut pages = vec![p0];
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "RST Comic",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &ComicKfxOptions::plain_single_pages(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        assert!(feature_names(&c).contains(&"yj_jpg_rst_marker_present".to_owned()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fused_precomputed_assets_skip_stage2_and_respect_cancellation() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-fused-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("fused.kfx");

        let cover_img = RgbImage::from_pixel(600, 900, Rgb([190, 80, 50]));
        let cover_bytes = crate::engine::images::encode_opaque_jpeg_rgb(&cover_img, 85).unwrap();
        let big_luma = vec![220u8; 2100 * 2100];

        let shared_spool = Mutex::new(MediaSpool::with_threshold(dir.join("shared.spool"), 0));
        let pre0 = PrecomputedPageAssets {
            thumbnail_jpeg: generate_page_thumbnail_from_rgb(&cover_img, Some(&shared_spool)),
            panels: Some(crate::engine::panels::detect_panels_from_luma(
                &vec![128u8; 600 * 900],
                600,
                900,
                true,
            )),
            hdv_tiles: None,
        };
        let pre1_tiles =
            generate_hdv_tiles_from_luma(&big_luma, 2100, 2100, 512, 512, 4, Some(&shared_spool))
                .expect("2100x2100 must produce HDV tiles");
        let pre1_bytes = pre1_tiles.total_bytes();
        let pre1 = PrecomputedPageAssets {
            thumbnail_jpeg: generate_page_thumbnail_from_luma(
                &big_luma,
                2100,
                2100,
                Some(&shared_spool),
            ),
            panels: Some(crate::engine::panels::detect_panels_from_luma(
                &big_luma, 2100, 2100, true,
            )),
            hdv_tiles: Some(pre1_tiles),
        };

        let mut pages = vec![
            PreparedPage {
                blob: MediaBlob::Memory(cover_bytes.clone()),
                width: 600,
                height: 900,
                source_bytes: cover_bytes.len() as u64,
                bytes: cover_bytes.len() as u64,
                color: true,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: 0,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
            // Intentionally EMPTY blob: proves Stage 2 skipped decoding page 1 completely!
            PreparedPage {
                blob: MediaBlob::Memory(Vec::new()),
                width: 2100,
                height: 2100,
                source_bytes: pre1_bytes,
                bytes: pre1_bytes,
                color: false,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: 1,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
        ];
        let mut precomputed = vec![pre0, pre1];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::GuidedView,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
            thumbnails: true,
            ..Default::default()
        };

        // Pre-cancelled writer aborts cleanly
        let cancelled = AtomicBool::new(true);
        let cancel_err = write_comic_kfx_with_options_cancellable(
            &mut pages,
            &out,
            "Fused Comic",
            "Author",
            "rtl",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            Some(&mut precomputed),
            Some(&shared_spool),
            Some(&cancelled),
            |_, _| {},
        )
        .unwrap_err()
        .to_string();
        assert!(
            cancel_err.contains(crate::engine::images::CANCELLED_ERROR_MARKER),
            "{cancel_err}"
        );

        // Live write succeeds using precomputed assets + shared spool with zero Stage 2 decode
        let summary = write_comic_kfx_with_options_cancellable(
            &mut pages,
            &out,
            "Fused Comic",
            "Author",
            "rtl",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            Some(&mut precomputed),
            Some(&shared_spool),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(summary.pages, 2);
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1_ion = c.entity_ion(164, e1_sid).unwrap();
        assert!(
            e1_ion.field(165).is_some(),
            "page 1 primary e1 must keep SD $165 fallback"
        );
        assert!(
            e1_ion.field(635).is_some(),
            "page 1 primary e1 must link $635 yj.variants"
        );
        assert!(
            e1_ion.field(214).is_some(),
            "page 1 must emit $214 thumbnail"
        );
        let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
        let e1_hd_ion = c.entity_ion(164, e1_hd_sid).unwrap();
        assert!(
            e1_hd_ion.field(636).is_some(),
            "page 1 variant e1-hd must emit $636 HDV tiles"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cover_page_supports_hdv_tiling_with_sd_fallback_and_optional_dep() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-hdv-cover-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("hdv-cover.kfx");

        let mut pages = vec![
            make_page(2200, 1600, false, Some("Cover")),
            make_page(600, 900, false, None),
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
            thumbnails: true,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "HDV Cover Comic",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        assert!(feature_names(&c).contains(&"yj_hdv".to_owned()));

        // Primary cover `e0` keeps monolithic SD `<= 1920px` `$165` JPEG AND links `$635: [e0-hd]`
        let e0_sid = c.symtab.lookup("e0").unwrap();
        let e0 = c.entity_ion(164, e0_sid).unwrap();
        let sd_loc = e0.field(165).and_then(IonValue::as_str).unwrap();
        assert_eq!(sd_loc, "resource/rsrc0");
        assert!(e0.field(422).and_then(IonValue::as_i64).unwrap() <= 1920);
        assert!(e0.field(423).and_then(IonValue::as_i64).unwrap() <= 1920);
        let sd_raw_sid = c.symtab.lookup(sd_loc).unwrap();
        let sd_raw = c.entity_raw(SID_RAW_MEDIA, sd_raw_sid).unwrap();
        let sd_img = image::load_from_memory(sd_raw).unwrap();
        assert!(sd_img.width() <= 1920 && sd_img.height() <= 1920);

        let e0_hd_sid = c.symtab.lookup("e0-hd").unwrap();
        assert_eq!(
            e0.field(635).and_then(IonValue::as_list).unwrap(),
            &[IonValue::Symbol(e0_hd_sid)]
        );
        let e0_hd = c.entity_ion(164, e0_hd_sid).unwrap();
        assert!(e0_hd.field(636).is_some());
        assert_eq!(e0_hd.field(422).and_then(IonValue::as_i64), Some(2200));
        assert_eq!(e0_hd.field(423).and_then(IonValue::as_i64), Some(1600));

        // Cover section `c0` lists `e0-hd` in `$255` optional_dependencies in `$419`
        let c0_sid = c.symtab.lookup("c0").unwrap();
        let deps = c
            .root_ion(SID_ENTITY_MAP)
            .unwrap()
            .field(253)
            .unwrap()
            .as_list()
            .unwrap();
        let c0_opt_deps: Vec<u32> = deps
            .iter()
            .filter(|d| d.field(155).and_then(IonValue::as_symbol) == Some(c0_sid))
            .filter_map(|d| d.field(255).and_then(IonValue::as_list))
            .flat_map(|list| list.iter().filter_map(IonValue::as_symbol))
            .collect();
        assert_eq!(c0_opt_deps, vec![e0_hd_sid]);

        // `$490 cover_image` stays `"e0"`
        let cover_img_val = c
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|g| g.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .and_then(|g| g.field(258))
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .find(|kv| kv.field(492).and_then(IonValue::as_str) == Some("cover_image"))
            .and_then(|kv| kv.field(307))
            .and_then(IonValue::as_str);
        assert_eq!(cover_img_val, Some("e0"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn emits_spec_compliant_page_list_and_page_exclusive_labeling_for_single_facing_and_dual() {
        fn unwrap_ann(v: &IonValue) -> &IonValue {
            match v {
                IonValue::Annotated(_, b) => b.as_ref(),
                other => other,
            }
        }

        fn extract_page_list(container: &KfxContainer, order_sid: u32) -> Vec<(String, i64, i64)> {
            let nav_orders = container.root_ion(389).unwrap().as_list().unwrap();
            let order = nav_orders
                .iter()
                .find(|o| o.field(178).and_then(IonValue::as_symbol) == Some(order_sid))
                .expect("expected reading order in $389");
            let containers = order.field(392).unwrap().as_list().unwrap();
            let pl = containers
                .iter()
                .map(unwrap_ann)
                .find(|c| c.field(235).and_then(IonValue::as_symbol) == Some(237))
                .expect("expected $237 page_list container");
            assert_eq!(
                pl.field(239).and_then(IonValue::as_symbol),
                container.symtab.lookup("nav_page_list"),
                "$237 container must use interned nav_page_list symbol"
            );
            pl.field(247)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .map(|unit| {
                    let u = unwrap_ann(unit);
                    let label = u
                        .field(241)
                        .unwrap()
                        .field(244)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let pos = u.field(246).unwrap();
                    let eid = pos.field(155).unwrap().as_i64().unwrap();
                    let off = pos.field(143).unwrap().as_i64().unwrap();
                    (label, eid, off)
                })
                .collect()
        }

        fn assert_page_exclusive_and_valid_eids(
            container: &KfxContainer,
            order_sid: u32,
            expected_count: usize,
        ) -> Vec<i64> {
            let ebook_meta = container
                .root_ion(490)
                .unwrap()
                .field(491)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .find(|g| g.field(495).and_then(IonValue::as_str) == Some("kindle_ebook_metadata"))
                .and_then(|g| g.field(258))
                .and_then(IonValue::as_list)
                .unwrap();
            assert!(
                ebook_meta.iter().any(|kv| {
                    kv.field(492).and_then(IonValue::as_str) == Some("user_visible_labeling")
                        && kv.field(307).and_then(IonValue::as_str) == Some("page_exclusive")
                }),
                "$490 kindle_ebook_metadata must contain user_visible_labeling = page_exclusive"
            );

            let pos_map_eids: std::collections::HashSet<i64> = container
                .root_ion(264)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .flat_map(|s| s.field(181).unwrap().as_list().unwrap().iter())
                .map(|v| v.as_i64().unwrap())
                .collect();
            let pid_map_eids: std::collections::HashSet<i64> = container
                .root_ion(265)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .filter_map(|e| e.field(185).and_then(IonValue::as_i64))
                .filter(|&eid| eid != 0)
                .collect();

            let entries = extract_page_list(container, order_sid);
            assert_eq!(entries.len(), expected_count);
            let mut eids = Vec::with_capacity(entries.len());
            for (idx, (label, eid, off)) in entries.into_iter().enumerate() {
                assert_eq!(label, (idx + 1).to_string());
                assert_eq!(off, 0);
                assert!(
                    pos_map_eids.contains(&eid),
                    "$237 target EID {eid} missing from $264 position_map"
                );
                assert!(
                    pid_map_eids.contains(&eid),
                    "$237 target EID {eid} missing from $265 position_id_map"
                );
                eids.push(eid);
            }
            assert!(
                eids.windows(2).all(|w| w[0] < w[1]),
                "$237 target EIDs must be strictly ascending: {eids:?}"
            );
            eids
        }

        let dir = std::env::temp_dir().join(format!("kindle-comic-pagelist-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // 1. Single-page comic (facing_pages = false): 3 pages -> "1", "2", "3" on $351
        {
            let out = dir.join("single.kfx");
            let mut pages = vec![
                make_page(600, 900, false, Some("Cover")),
                make_page(600, 900, false, Some("Page 2")),
                make_page(600, 900, false, None),
            ];
            write_comic_kfx_with_options(
                &mut pages,
                &out,
                "Single Page Comic",
                "Author",
                "ltr",
                &Uuid::new_v4().to_string(),
                None,
                &ComicKfxOptions::plain_single_pages(),
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
            let pl_eids = assert_page_exclusive_and_valid_eids(&c, 351, 3);
            let loc_eids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
                .field(182)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .map(|l| l.field(155).unwrap().as_i64().unwrap())
                .collect();
            assert_eq!(pl_eids, loc_eids);
        }

        // 2. Facing-page spread + Connected DPS + trailing single page:
        //    5 pages across 4 sections (c0 cover, c1 facing p1+p2, c2 wide DPS p3, c3 single p4)
        //    -> $237 must emit 5 labels "1".."5" targeting BOTH children of facing spread l1!
        {
            let out = dir.join("facing.kfx");
            let mut pages = vec![
                make_page(600, 900, false, Some("Cover")),
                make_page(600, 900, false, Some("Ch 1")),
                make_page(600, 900, false, None),
                make_page(1200, 900, false, None), // wide DPS
                make_page(600, 900, false, None),  // unpaired trailing single
            ];
            let opts = ComicKfxOptions {
                panel_mode: ComicPanelMode::VirtualPanels,
                facing_pages: true,
                thumbnails: true,
                ..Default::default()
            };
            write_comic_kfx_with_options(
                &mut pages,
                &out,
                "Facing Comic",
                "Author",
                "rtl",
                &Uuid::new_v4().to_string(),
                None,
                &opts,
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
            let pl_eids = assert_page_exclusive_and_valid_eids(&c, 351, 5);
            let l1_sid = c.symtab.lookup("l1").unwrap();
            let l1_children = c
                .entity_ion(259, l1_sid)
                .unwrap()
                .field(146)
                .unwrap()
                .as_list()
                .unwrap();
            assert_eq!(l1_children.len(), 2);
            assert_eq!(
                pl_eids[1],
                l1_children[0].field(155).unwrap().as_i64().unwrap()
            );
            assert_eq!(
                pl_eids[2],
                l1_children[1].field(155).unwrap().as_i64().unwrap()
            );
            let loc_eids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
                .field(182)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .map(|l| l.field(155).unwrap().as_i64().unwrap())
                .collect();
            assert_eq!(pl_eids, loc_eids);
        }

        // 3. Opt-in Kindle Magazine (`is_magazine: true`) dual reading order ($351 reflow + $701 fixed):
        //    emits `MAGZ` + `periodicals_generation_V2` and attaches `$237 page_list` to `$701`.
        {
            let out = dir.join("dual-magz.kfx");
            let mut pages = vec![
                make_page(600, 900, false, None),
                make_page(600, 900, false, None),
                make_page(600, 900, false, None),
            ];
            let opts = ComicKfxOptions {
                panel_mode: ComicPanelMode::Off,
                facing_pages: true,
                thumbnails: false,
                is_magazine: true,
                page_annotations: vec![
                    ComicPageAnnotations {
                        reflow_text: Some("Cover text".into()),
                        ..Default::default()
                    },
                    ComicPageAnnotations {
                        reflow_text: Some("Page 2 text".into()),
                        ..Default::default()
                    },
                    ComicPageAnnotations {
                        reflow_text: Some("Page 3 text".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            write_comic_kfx_with_options(
                &mut pages,
                &out,
                "Dual Magazine",
                "Author",
                "ltr",
                &Uuid::new_v4().to_string(),
                None,
                &opts,
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
            assert!(feature_names(&c).contains(&"multiple_reading_orders-switchable".to_owned()));
            assert!(c.root_ion(538).unwrap().field(702).is_some());
            let _ = assert_page_exclusive_and_valid_eids(&c, 701, 3);
            let reflow_order = c
                .root_ion(389)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .find(|o| o.field(178).and_then(IonValue::as_symbol) == Some(351))
                .unwrap();
            let reflow_has_pl = reflow_order
                .field(392)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .map(unwrap_ann)
                .any(|nc| nc.field(235).and_then(IonValue::as_symbol) == Some(237));
            assert!(
                !reflow_has_pl,
                "$351 reflow nav must not duplicate fixed $237 page_list"
            );
        }

        // 4. Default PDOC/EBOK book (`is_magazine: false`) with Guided View panels + `reflow_text`
        //    annotations: must stay a single `$351` illustrated reading order with `$237 page_list`
        //    on `$351`, deduplicated `$157 s_gv_N` styles, ZERO `$701`/`$702`, and ZERO `s_reflow_text`.
        {
            let out = dir.join("pdoc-single-order.kfx");
            let mut pages = vec![
                make_page(600, 900, false, Some("Cover")),
                make_page(600, 900, true, Some("Chapter 1")),
                make_page(600, 900, true, None),
            ];
            let opts = ComicKfxOptions {
                panel_mode: ComicPanelMode::GuidedView,
                facing_pages: true,
                thumbnails: true,
                page_annotations: vec![
                    ComicPageAnnotations {
                        reflow_text: Some("Cover text".into()),
                        ..Default::default()
                    },
                    ComicPageAnnotations {
                        reflow_text: Some("Page 2 text".into()),
                        ..Default::default()
                    },
                    ComicPageAnnotations {
                        reflow_text: Some("Page 3 text".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            write_comic_kfx_with_options(
                &mut pages,
                &out,
                "Regular FXL Guided View Comic",
                "Author",
                "ltr",
                &Uuid::new_v4().to_string(),
                None,
                &opts,
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
            assert!(!feature_names(&c).contains(&"multiple_reading_orders-switchable".to_owned()));
            assert!(feature_names(&c).contains(&"yj_publisher_panels".to_owned()));
            assert!(c.root_ion(538).unwrap().field(702).is_none());
            assert_eq!(
                c.root_ion(538)
                    .unwrap()
                    .field(169)
                    .unwrap()
                    .as_list()
                    .unwrap()
                    .len(),
                1
            );
            assert!(c.symtab.lookup("s_reflow_text").is_none());
            assert!(c.symtab.lookup("s_gv_0").is_some());
            let _ = assert_page_exclusive_and_valid_eids(&c, 351, 3);
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn webtoon_scroll_emits_int_capability_without_fixed_layout_preemption() {
        let dir = std::env::temp_dir().join(format!("kindle-wt-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("webtoon.kfx");
        let jpg =
            crate::engine::images::encode_opaque_jpeg_rgb(&RgbImage::new(800, 1200), 80).unwrap();
        let mut pages = vec![
            PreparedPage {
                blob: MediaBlob::Memory(jpg.clone()),
                width: 800,
                height: 1200,
                source_bytes: jpg.len() as u64,
                bytes: jpg.len() as u64,
                color: true,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: 0,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
            PreparedPage {
                blob: MediaBlob::Memory(jpg.clone()),
                width: 800,
                height: 1200,
                source_bytes: jpg.len() as u64,
                bytes: jpg.len() as u64,
                color: true,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: 1,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
        ];
        let opts = ComicKfxOptions {
            webtoon_scroll: true,
            panel_mode: ComicPanelMode::GuidedView,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Webtoon Strip",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let bm = c.root_ion(490).unwrap();
        let cap_entries: Vec<(String, IonValue)> = bm
            .field(491)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .find(|g| g.field(495).and_then(IonValue::as_str) == Some("kindle_capability_metadata"))
            .and_then(|g| g.field(258))
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(|kv| Some((kv.field(492)?.as_str()?.to_owned(), kv.field(307)?.clone())))
            .collect();
        assert!(
            cap_entries
                .iter()
                .any(|(k, v)| k == "yj_forced_continuous_scroll" && v.as_i64() == Some(1)),
            "WebtoonsReadingViewController requires integer capability yj_forced_continuous_scroll=1"
        );
        assert!(
            !cap_entries.iter().any(|(k, _)| k == "yj_fixed_layout"),
            "yj_fixed_layout must be omitted so GenericFixedFormatViewController does not preempt WebtoonsReadingViewController"
        );
        assert!(
            !cap_entries.iter().any(|(k, _)| k == "yj_publisher_panels"),
            "yj_publisher_panels must be omitted so GuidedViewController does not preempt WebtoonsReadingViewController"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
