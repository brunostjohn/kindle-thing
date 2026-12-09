mod ion_emit;
mod math_chars;
mod math_compile;
mod math_glyphs_greek;
mod math_glyphs_latin;
mod math_glyphs_ops_a;
mod math_glyphs_ops_b;
mod math_glyphs_stretch;
mod math_layout_blocks;
mod math_layout_row;
mod math_metrics;
mod math_readable;
mod svg_color;
mod svg_compile;
mod svg_gradient;
mod svg_gradient_emit;
mod svg_path;
mod svg_poly;
#[cfg(test)]
mod tests;

pub use ion_emit::{kvg_drawing_to_ion, mathml_to_ion};
pub use math_compile::{compile_mathml_dom, compile_mathml_xml};
pub use svg_color::parse_svg_color;
pub use svg_compile::{compile_svg_dom, compile_svg_xml};
pub use svg_path::parse_svg_path_d;

use kt_ion::{IonValue, SID_NAME};
use math_chars::GlyphKey;
use math_glyphs_stretch::build_glyph_key_path;
use rustc_hash::FxHashMap;

const MAX_KVG_TREE_DEPTH: usize = 64;

// Amazon KFX KVG path command opcodes verified from Kindle Previewer 3.107.0 output:
// 0 = moveTo(x, y)
// 1 = lineTo(x, y)
// 2 = quadTo(cx, cy, x, y)
// 3 = cubicTo(cx1, cy1, cx2, cy2, x, y)
// 4 = closePath()

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KvgPath(pub Vec<f64>);

impl KvgPath {
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.0.extend_from_slice(&[0.0, x, y]);
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        self.0.extend_from_slice(&[1.0, x, y]);
    }

    pub fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        self.0.extend_from_slice(&[2.0, cx, cy, x, y]);
    }

    pub fn cubic_to(&mut self, cx1: f64, cy1: f64, cx2: f64, cy2: f64, x: f64, y: f64) {
        self.0.extend_from_slice(&[3.0, cx1, cy1, cx2, cy2, x, y]);
    }

    pub fn close(&mut self) {
        self.0.push(4.0);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Canonicalize a single closed 4-vertex axis-aligned rectangle path
    /// (`[0, x0, y0, 1, x1, y1, 1, x2, y2, 1, x3, y3, 4]`) to start at top-left
    /// `(min_x, min_y)` going clockwise.
    ///
    /// Kindle's KRF4 KVG fast-path rectangle renderer only triggers on single-subpath
    /// 4-vertex rectangles and treats `pt0` as top-left `(x, y)` with positive `(|dx|, |dy|)`
    /// extents, shifting glyphs whose OpenType outline starts at bottom-right (notably
    /// STIX Two Math's `−`, `-`, `_`, `|`) rightwards onto the following glyph. Multi-subpath
    /// glyphs (like `□` or `=`) are left untouched to preserve non-zero-winding hole polarity.
    pub fn canonicalize_axis_aligned_rects(&mut self) {
        let data = &mut self.0;
        if data.len() != 13 {
            return;
        }
        if (data[0] as i32) != 0
            || (data[3] as i32) != 1
            || (data[6] as i32) != 1
            || (data[9] as i32) != 1
            || (data[12] as i32) != 4
        {
            return;
        }
        let pts = [
            (data[1], data[2]),
            (data[4], data[5]),
            (data[7], data[8]),
            (data[10], data[11]),
        ];
        let eps = 1e-5;
        let all_axis_aligned = (0..4).all(|k| {
            let (ax, ay) = pts[k];
            let (bx, by) = pts[(k + 1) % 4];
            (ax - bx).abs() <= eps || (ay - by).abs() <= eps
        });
        if !all_axis_aligned {
            return;
        }
        let min_x = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        if max_x - min_x > eps && max_y - min_y > eps {
            data[1] = min_x;
            data[2] = min_y;
            data[4] = max_x;
            data[5] = min_y;
            data[7] = max_x;
            data[8] = max_y;
            data[10] = min_x;
            data[11] = max_y;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KvgShape {
    pub path_index: usize,
    pub transform: [f64; 6],
    pub fill_color: Option<u32>,
    pub fill_opacity: Option<f64>,
    pub fill_rule_evenodd: bool,
    pub stroke_color: Option<u32>,
    pub stroke_width: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KvgDrawing {
    pub view_width: f64,
    pub view_height: f64,
    pub width_em: f64,
    pub height_em: f64,
    pub is_text_glyphs: bool,
    pub alt_text: String,
    pub shapes: Vec<KvgShape>,
}

#[derive(Clone, Debug, Default)]
pub struct PathBundleBuilder {
    pub paths: Vec<KvgPath>,
    path_dedup: FxHashMap<Box<[u64]>, usize>,
    scratch_key: Vec<u64>,
    math_glyph_cache: FxHashMap<GlyphKey, usize>,
}

impl PathBundleBuilder {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn push_path(&mut self, mut path: KvgPath) -> usize {
        path.canonicalize_axis_aligned_rects();
        self.scratch_key.clear();
        self.scratch_key.extend(
            path.0
                .iter()
                .map(|&v| if v == 0.0 { 0 } else { v.to_bits() }),
        );
        if let Some(&idx) = self.path_dedup.get(self.scratch_key.as_slice()) {
            return idx;
        }
        let idx = self.paths.len();
        let key: Box<[u64]> = self.scratch_key.as_slice().into();
        self.paths.push(path);
        self.path_dedup.insert(key, idx);
        idx
    }

    fn push_math_glyph_key(&mut self, key: GlyphKey) -> usize {
        if let Some(&idx) = self.math_glyph_cache.get(&key) {
            return idx;
        }
        let idx = self.push_path(build_glyph_key_path(key));
        self.math_glyph_cache.insert(key, idx);
        idx
    }

    /// Encode `$692 path_bundle` Ion struct: `{ $4(name): bundle_sid, $693(path_list): [[...], ...] }`.
    pub fn to_ion(&self, bundle_sid: u32) -> IonValue {
        let path_list = self
            .paths
            .iter()
            .map(|p| IonValue::List(p.0.iter().map(|&v| IonValue::dec_from_f64(v)).collect()))
            .collect();
        IonValue::Struct(vec![
            (SID_NAME, IonValue::Symbol(bundle_sid)),
            (693, IonValue::List(path_list)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MathMlBlock {
    pub raw_mathml: String,
    pub readable_alt: String,
    pub display_block: bool,
    pub kvg_preview: KvgDrawing,
}
