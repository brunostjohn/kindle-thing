// Auto-generated from STIX Two Math (STIXTwoMath.otf) — SIL Open Font License, Version 1.1.
// Copyright (c) 2001-2021 by the STI Pub Companies, consisting of the American Institute of
// Physics, the American Mathematical Society, the American Physical Society, the Institute of
// Electrical and Electronics Engineers, the American Chemical Society, and Elsevier Inc.
// Licensed under the SIL Open Font License, Version 1.1 (https://scripts.sil.org/OFL).
//
// Compact, zero-dependency, pure-Rust filled cubic-Bezier vector glyph outlines for KFX KVG
// MathML rendering. Coordinates are integer font units (1000 units = 1 em, Y-up baseline = 0).

mod coords_00;
mod coords_01;
mod coords_02;
mod coords_03;
mod glyphs_00;
mod glyphs_01;
mod glyphs_02;
mod glyphs_03;
mod glyphs_04;
mod glyphs_05;
mod glyphs_06;
mod glyphs_07;
mod glyphs_08;
mod glyphs_09;
mod glyphs_10;
mod ops;

use crate::kvg::KvgPath;
use ops::OPS;

/// Scale converting STIX Two Math font units (1000 UPM, sCapHeight=657, sxHeight=473)
/// into `kvg` canonical math layout coordinates (`1 em = 16.0` layout units, ~12.5 cap height).
pub const STIX_TO_KVG: f64 = 19.4 / 1000.0;

static GLYPH_CHUNKS: &[&[MathFontGlyph]] = &[
    glyphs_00::GLYPHS,
    glyphs_01::GLYPHS,
    glyphs_02::GLYPHS,
    glyphs_03::GLYPHS,
    glyphs_04::GLYPHS,
    glyphs_05::GLYPHS,
    glyphs_06::GLYPHS,
    glyphs_07::GLYPHS,
    glyphs_08::GLYPHS,
    glyphs_09::GLYPHS,
    glyphs_10::GLYPHS,
];

static COORD_CHUNKS: &[&[i16]] = &[
    coords_00::COORDS,
    coords_01::COORDS,
    coords_02::COORDS,
    coords_03::COORDS,
];

#[inline]
fn coord_at(mut idx: usize) -> i16 {
    for chunk in COORD_CHUNKS {
        if idx < chunk.len() {
            return chunk[idx];
        }
        idx -= chunk.len();
    }
    panic!("STIX math font coordinate index out of bounds")
}

#[derive(Clone, Copy, Debug)]
pub struct MathFontGlyph {
    pub codepoint: u32,
    pub italic: bool,
    pub adv: i16,
    pub ascent: i16,
    pub descent: i16,
    pub ic: i16,
    pub(super) ops_start: u32,
    pub(super) ops_len: u16,
    pub(super) coords_start: u32,
}

impl MathFontGlyph {
    pub fn to_kvg_path(self) -> KvgPath {
        let ops = &OPS[self.ops_start as usize..(self.ops_start as usize + self.ops_len as usize)];
        let mut ci = self.coords_start as usize;
        let mut out = KvgPath(Vec::with_capacity(ops.len() * 4));
        for &op in ops {
            match op {
                0 => {
                    let x = coord_at(ci) as f64 * STIX_TO_KVG;
                    let y = -(coord_at(ci + 1) as f64) * STIX_TO_KVG;
                    ci += 2;
                    out.move_to(x, y);
                }
                1 => {
                    let x = coord_at(ci) as f64 * STIX_TO_KVG;
                    let y = -(coord_at(ci + 1) as f64) * STIX_TO_KVG;
                    ci += 2;
                    out.line_to(x, y);
                }
                3 => {
                    let x1 = coord_at(ci) as f64 * STIX_TO_KVG;
                    let y1 = -(coord_at(ci + 1) as f64) * STIX_TO_KVG;
                    let x2 = coord_at(ci + 2) as f64 * STIX_TO_KVG;
                    let y2 = -(coord_at(ci + 3) as f64) * STIX_TO_KVG;
                    let x3 = coord_at(ci + 4) as f64 * STIX_TO_KVG;
                    let y3 = -(coord_at(ci + 5) as f64) * STIX_TO_KVG;
                    ci += 6;
                    out.cubic_to(x1, y1, x2, y2, x3, y3);
                }
                4 => out.close(),
                _ => {}
            }
        }
        out.canonicalize_axis_aligned_rects();
        out
    }
}

/// Look up an authentic filled STIX Two Math glyph for `(ch, italic)`.
/// Returns `(glyph, used_native_italic)` where `used_native_italic` is `true` if a genuine
/// mathematical-italic outline was matched (so the caller should NOT apply synthetic skew).
pub fn lookup_math_glyph(ch: char, italic: bool) -> Option<(MathFontGlyph, bool)> {
    let cp = ch as u32;
    let chunk = GLYPH_CHUNKS
        .iter()
        .copied()
        .find(|c| c.last().is_some_and(|g| cp <= g.codepoint))?;
    match chunk.binary_search_by_key(&(cp, italic), |g| (g.codepoint, g.italic)) {
        Ok(idx) => Some((chunk[idx], italic)),
        Err(idx) if italic && idx > 0 && chunk[idx - 1].codepoint == cp => {
            // Chunks never split a codepoint; `(cp, false)` immediately precedes `(cp, true)`.
            Some((chunk[idx - 1], false))
        }
        Err(_) => None,
    }
}
