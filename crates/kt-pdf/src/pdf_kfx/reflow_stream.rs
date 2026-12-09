use super::reflow_types::{
    PdfFontStyle, PdfPlacedImage, PdfTextSpan, mul_pdf_matrix, transform_point_to_upright,
};
use crate::pdf_lowlevel::{
    decode_hex_nibbles_into, is_pdf_whitespace, is_pdf_ws_or_delim, skip_pdf_inline_image,
};
use kt_core::text::win1252_byte_to_char;
use std::collections::HashMap;

pub(super) fn extract_positioned_items_from_pdf_stream(
    stream: &[u8],
    page_box: [f64; 4],
    rotation: i32,
    font_styles: &HashMap<String, PdfFontStyle>,
) -> (Vec<PdfTextSpan>, Vec<PdfPlacedImage>) {
    const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut spans: Vec<PdfTextSpan> = Vec::new();
    let mut placed_images: Vec<PdfPlacedImage> = Vec::new();

    let mut ctm = IDENTITY;
    let mut ctm_stack: Vec<[f64; 6]> = Vec::new();
    let mut in_text = false;
    let mut tm = IDENTITY;
    let mut tlm = IDENTITY;
    let mut cur_font_size = 12.0_f64;
    let mut cur_font_style = PdfFontStyle::default();
    let mut text_leading = 0.0_f64;
    let mut horiz_scale = 1.0_f64;

    let mut nums: Vec<f64> = Vec::with_capacity(8);
    let mut last_name: Option<String> = None;
    let mut pending_text = String::new();
    let mut pending_tj_kern = 0.0_f64;
    let mut hex_scratch: Vec<u8> = Vec::new();

    let mut i = 0usize;
    while i < stream.len() {
        let b = stream[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'/' {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            if let Ok(name) = std::str::from_utf8(&stream[start..i]) {
                last_name = Some(name.to_owned());
            }
            continue;
        }
        if b == b'(' {
            i = parse_pdf_literal_into(stream, i, &mut pending_text);
            continue;
        }
        if b == b'<' {
            if stream.get(i + 1) == Some(&b'<') {
                i += 2;
                continue;
            }
            if let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>') {
                decode_pdf_hex_into(
                    &stream[i + 1..i + 1 + close],
                    &mut hex_scratch,
                    &mut pending_text,
                );
                i = i + 2 + close;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'>' {
            i += if stream.get(i + 1) == Some(&b'>') {
                2
            } else {
                1
            };
            continue;
        }
        if b == b'[' {
            let arr_start = pending_text.len();
            i += 1;
            while i < stream.len() && stream[i] != b']' {
                if stream[i] == b'(' {
                    i = parse_pdf_literal_into(stream, i, &mut pending_text);
                } else if stream[i] == b'<' && stream.get(i + 1) != Some(&b'<') {
                    if let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>') {
                        decode_pdf_hex_into(
                            &stream[i + 1..i + 1 + close],
                            &mut hex_scratch,
                            &mut pending_text,
                        );
                        i = i + 2 + close;
                    } else {
                        i += 1;
                    }
                } else if stream[i] == b'-'
                    || stream[i] == b'+'
                    || stream[i] == b'.'
                    || stream[i].is_ascii_digit()
                {
                    let start = i;
                    i += 1;
                    while i < stream.len() && (stream[i].is_ascii_digit() || stream[i] == b'.') {
                        i += 1;
                    }
                    if let Ok(kern) = std::str::from_utf8(&stream[start..i])
                        .unwrap_or("")
                        .parse::<f64>()
                    {
                        pending_tj_kern += -kern / 1000.0;
                        if kern < -180.0 && !pending_text[arr_start..].ends_with(' ') {
                            pending_text.push(' ');
                        }
                    }
                } else {
                    i += 1;
                }
            }
            if i < stream.len() && stream[i] == b']' {
                i += 1;
            }
            continue;
        }
        if b == b'-' || b == b'+' || b == b'.' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < stream.len() && (stream[i].is_ascii_digit() || stream[i] == b'.') {
                i += 1;
            }
            if let Ok(n) = std::str::from_utf8(&stream[start..i])
                .unwrap_or("")
                .parse::<f64>()
            {
                if nums.len() >= 16 {
                    nums.remove(0);
                }
                nums.push(n);
            }
            continue;
        }
        if b == b'\'' || b == b'"' || b.is_ascii_alphabetic() {
            let start = i;
            if b == b'\'' || b == b'"' {
                i += 1;
            } else {
                i += 1;
                while i < stream.len()
                    && (stream[i].is_ascii_alphanumeric() || matches!(stream[i], b'*' | b'\''))
                {
                    i += 1;
                }
            }
            let op = std::str::from_utf8(&stream[start..i]).unwrap_or("");
            match op {
                "BI" => {
                    i = skip_pdf_inline_image(stream, i);
                }
                "q" => {
                    if ctm_stack.len() < 64 {
                        ctm_stack.push(ctm);
                    }
                }
                "Q" => {
                    if let Some(prev) = ctm_stack.pop() {
                        ctm = prev;
                    }
                }
                "cm" if nums.len() >= 6 => {
                    let s = nums.len() - 6;
                    let m = [
                        nums[s],
                        nums[s + 1],
                        nums[s + 2],
                        nums[s + 3],
                        nums[s + 4],
                        nums[s + 5],
                    ];
                    ctm = mul_pdf_matrix(m, ctm);
                }
                "Do" => {
                    if let Some(ref name) = last_name {
                        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
                        let mut x0 = f64::INFINITY;
                        let mut y0 = f64::INFINITY;
                        let mut x1 = f64::NEG_INFINITY;
                        let mut y1 = f64::NEG_INFINITY;
                        for (cx, cy) in corners {
                            let px = cx * ctm[0] + cy * ctm[2] + ctm[4];
                            let py = cx * ctm[1] + cy * ctm[3] + ctm[5];
                            let (ux, uy) = transform_point_to_upright(px, py, page_box, rotation);
                            x0 = x0.min(ux);
                            y0 = y0.min(uy);
                            x1 = x1.max(ux);
                            y1 = y1.max(uy);
                        }
                        if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                            placed_images.push(PdfPlacedImage {
                                xobj_name: name.clone(),
                                x0,
                                y0,
                                x1,
                                y1,
                            });
                        }
                    }
                }
                "BT" => {
                    in_text = true;
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "ET" => {
                    in_text = false;
                }
                "Tf" => {
                    if let Some(&sz) = nums.last()
                        && sz.is_finite()
                        && sz.abs() > 0.01
                    {
                        cur_font_size = sz.abs();
                    }
                    if let Some(ref name) = last_name {
                        cur_font_style = font_styles.get(name).copied().unwrap_or_default();
                    }
                }
                "TL" => {
                    if let Some(&lead) = nums.last()
                        && lead.is_finite()
                    {
                        text_leading = lead;
                    }
                }
                "Tz" => {
                    if let Some(&sc) = nums.last()
                        && sc.is_finite()
                        && sc.abs() > 0.1
                    {
                        horiz_scale = (sc.abs() / 100.0).clamp(0.1, 10.0);
                    }
                }
                "Tm" if in_text && nums.len() >= 6 => {
                    let s = nums.len() - 6;
                    tm = [
                        nums[s],
                        nums[s + 1],
                        nums[s + 2],
                        nums[s + 3],
                        nums[s + 4],
                        nums[s + 5],
                    ];
                    tlm = tm;
                }
                "Td" if in_text && nums.len() >= 2 => {
                    let tx = nums[nums.len() - 2];
                    let ty = nums[nums.len() - 1];
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
                "TD" if in_text && nums.len() >= 2 => {
                    let tx = nums[nums.len() - 2];
                    let ty = nums[nums.len() - 1];
                    text_leading = -ty;
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
                "T*" if in_text => {
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -text_leading], tlm);
                    tm = tlm;
                }
                "Tj" | "TJ" | "'" | "\"" if in_text => {
                    if matches!(op, "'" | "\"") {
                        tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -text_leading], tlm);
                        tm = tlm;
                    }
                    let m = mul_pdf_matrix(tm, ctm);
                    let (x, y) = transform_point_to_upright(m[4], m[5], page_box, rotation);
                    let v_scale = m[2].hypot(m[3]).max(0.01);
                    let h_scale = m[0].hypot(m[1]).max(0.01);
                    let eff_fs = (cur_font_size * v_scale).clamp(2.0, 144.0);
                    let char_count = pending_text.chars().count();
                    let est_text_w = (char_count as f64 * 0.50 + pending_tj_kern.max(0.0))
                        * cur_font_size
                        * horiz_scale;
                    let est_vis_w = est_text_w * h_scale;
                    tm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, est_text_w, 0.0], tm);

                    if !pending_text.trim().is_empty() {
                        spans.push(PdfTextSpan {
                            x,
                            y,
                            end_x: x + est_vis_w,
                            font_size: eff_fs,
                            is_bold: cur_font_style.is_bold,
                            is_italic: cur_font_style.is_italic,
                            text: std::mem::take(&mut pending_text),
                        });
                    }
                }
                _ => {}
            }
            nums.clear();
            last_name = None;
            pending_text.clear();
            pending_tj_kern = 0.0;
            continue;
        }
        i += 1;
    }

    (spans, placed_images)
}

fn parse_pdf_literal_into(stream: &[u8], start: usize, out: &mut String) -> usize {
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < stream.len() && depth > 0 {
        let b = stream[i];
        match b {
            b'\\' if i + 1 < stream.len() => {
                i += 1;
                let esc = stream[i];
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' | b'f' => {}
                    b'0'..=b'7' => {
                        let mut oct = (esc - b'0') as u32;
                        for _ in 0..2 {
                            if i + 1 < stream.len() && (b'0'..=b'7').contains(&stream[i + 1]) {
                                i += 1;
                                oct = (oct << 3) | ((stream[i] - b'0') as u32);
                            } else {
                                break;
                            }
                        }
                        if let Some(ch) = char::from_u32(oct) {
                            out.push(ch);
                        }
                    }
                    b'\n' => {}
                    b'\r' => {
                        if stream.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    other => out.push(other as char),
                }
            }
            b'(' => {
                depth += 1;
                out.push('(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(')');
                }
            }
            other => {
                out.push(win1252_byte_to_char(other));
            }
        }
        i += 1;
    }
    i
}

fn decode_pdf_hex_into(hex_bytes: &[u8], scratch: &mut Vec<u8>, dst: &mut String) {
    decode_hex_nibbles_into(hex_bytes, scratch);
    if scratch.starts_with(&[0xFE, 0xFF]) {
        for ch in char::decode_utf16(
            scratch[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c)),
        ) {
            dst.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        return;
    }
    for &b in scratch.iter() {
        dst.push(win1252_byte_to_char(b));
    }
}
