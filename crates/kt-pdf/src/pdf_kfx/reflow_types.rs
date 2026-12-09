use crate::pdf_lowlevel::{
    PdfDictIter, PdfFileIndexReader, parse_exact_indirect_ref, parse_first_indirect_ref,
    pdf_dict_get, resolve_pdf_value_cow,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PdfFontStyle {
    pub(super) is_bold: bool,
    pub(super) is_italic: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PdfTextSpan {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) end_x: f64,
    pub(super) font_size: f64,
    pub(super) is_bold: bool,
    pub(super) is_italic: bool,
    pub(super) text: String,
}

#[derive(Clone, Debug)]
pub(super) struct PdfPlacedImage {
    pub(super) xobj_name: String,
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
}

#[derive(Clone, Debug)]
pub(super) struct PdfVisualLine {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) font_size: f64,
    pub(super) is_bold: bool,
    pub(super) is_italic: bool,
    pub(super) text: String,
    pub(super) column: u8,
}

#[derive(Clone, Debug)]
pub(super) struct PdfExtractedFigure {
    pub(super) y_top: f64,
    pub(super) y_bottom: f64,
    pub(super) jpeg_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PdfPageLayout {
    pub(super) height_pt: f64,
    pub(super) lines: Vec<PdfVisualLine>,
    pub(super) figures: Vec<PdfExtractedFigure>,
}

#[derive(Clone, Debug)]
pub(super) enum PdfBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
        indented: bool,
        is_italic_only: bool,
    },
    Caption {
        text: String,
    },
    Figure {
        href: String,
        alt: String,
        caption: Option<String>,
    },
}

#[inline]
pub(super) fn mul_pdf_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

#[inline]
pub(super) fn transform_point_to_upright(
    x: f64,
    y: f64,
    page_box: [f64; 4],
    rotation: i32,
) -> (f64, f64) {
    let bx0 = page_box[0].min(page_box[2]);
    let by0 = page_box[1].min(page_box[3]);
    let rw = (page_box[2] - page_box[0]).abs().max(1.0);
    let rh = (page_box[3] - page_box[1]).abs().max(1.0);
    let lx = x - bx0;
    let ly = y - by0;
    match rotation.rem_euclid(360) {
        90 => (ly, rw - lx),
        180 => (rw - lx, rh - ly),
        270 => (rh - ly, lx),
        _ => (lx, ly),
    }
}

fn classify_pdf_basefont(basefont: &str) -> PdfFontStyle {
    let lower = basefont.to_ascii_lowercase();
    let is_bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("demi")
        || lower.contains("medi")
        || lower.contains("semi")
        || lower.contains("cmbx")
        || lower.contains("cmmib")
        || lower.contains("sfbx")
        || lower.ends_with("-b")
        || lower.ends_with(",b");
    let is_italic = lower.contains("italic")
        || lower.contains("oblique")
        || lower.contains("slant")
        || lower.contains("cmti")
        || lower.contains("cmsl")
        || lower.contains("sfti");
    PdfFontStyle { is_bold, is_italic }
}

pub(super) fn parse_page_resources_fonts_and_xobjects(
    reader: &mut PdfFileIndexReader<'_>,
    page_dict: &str,
    inherited_resources: Option<&str>,
) -> (HashMap<String, PdfFontStyle>, HashMap<String, u32>) {
    let mut fonts: HashMap<String, PdfFontStyle> = HashMap::new();
    let mut xobjects: HashMap<String, u32> = HashMap::new();

    let res_raw = pdf_dict_get(page_dict, "/Resources").or(inherited_resources);
    let Some(res_raw) = res_raw else {
        return (fonts, xobjects);
    };
    let res_dict = resolve_pdf_value_cow(res_raw, reader);

    if let Some(font_raw) = pdf_dict_get(res_dict.as_ref(), "/Font") {
        let font_dict = resolve_pdf_value_cow(font_raw, reader);
        for (fkey, fval) in PdfDictIter::new(font_dict.as_ref()) {
            let fobj = resolve_pdf_value_cow(fval, reader);
            let style = pdf_dict_get(fobj.as_ref(), "/BaseFont")
                .map(classify_pdf_basefont)
                .unwrap_or_default();
            fonts.insert(fkey.to_owned(), style);
        }
    }

    if let Some(xobj_raw) = pdf_dict_get(res_dict.as_ref(), "/XObject") {
        let xobj_dict = resolve_pdf_value_cow(xobj_raw, reader);
        for (xkey, xval) in PdfDictIter::new(xobj_dict.as_ref()) {
            if let Some(obj_num) =
                parse_exact_indirect_ref(xval).or_else(|| parse_first_indirect_ref(xval))
            {
                xobjects.insert(xkey.to_owned(), obj_num);
            }
        }
    }

    (fonts, xobjects)
}
