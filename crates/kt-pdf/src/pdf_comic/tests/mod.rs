mod custom_source;
mod detection;
mod filters_and_edge;
mod render_and_sessions;

use flate2::{Compression, write::ZlibEncoder};
use image::{Rgb, RgbImage};
use kt_media::images::encode_opaque_jpeg_rgb;
use std::{collections::HashMap, fs, io::Write as _, path::PathBuf};
use uuid::Uuid;

pub(super) fn temp_pdf_path(tag: &str, name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("kindle-pdf-comic-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    (dir, path)
}

pub(super) fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

pub(super) fn make_solid_jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = RgbImage::from_pixel(w, h, Rgb(rgb));
    encode_opaque_jpeg_rgb(&img, 90).unwrap()
}

/// Build a spec-compliant PDF with valid byte-offset `xref` table and `startxref`.
pub(super) fn build_valid_pdf_with_xref(
    objects: &[(u32, Vec<u8>)],
    root_obj: u32,
    info_obj: Option<u32>,
) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
    let max_num = objects.iter().map(|(n, _)| *n).max().unwrap_or(0);
    let mut offsets: HashMap<u32, usize> = HashMap::new();
    for (num, body) in objects {
        offsets.insert(*num, pdf.len());
        pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        if !body.ends_with(b"\n") {
            pdf.push(b'\n');
        }
        pdf.extend_from_slice(b"endobj\n");
    }
    let xref_off = pdf.len();
    let size = max_num + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for num in 1..=max_num {
        if let Some(&off) = offsets.get(&num) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    let info_part = info_obj
        .map(|n| format!(" /Info {n} 0 R"))
        .unwrap_or_default();
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {size} /Root {root_obj} 0 R{info_part} >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

pub(super) fn make_stream_obj(dict_inner: &str, stream_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "<< {dict_inner} /Length {} >>\nstream\n",
            stream_bytes.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(stream_bytes);
    out.extend_from_slice(b"\nendstream");
    out
}
